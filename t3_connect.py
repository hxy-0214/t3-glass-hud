"""Read selected thread metrics over the paired T3 Connect environment's HTTPS API."""

from __future__ import annotations

import base64
import ctypes
import ctypes.wintypes as win
import hashlib
import json
import re
import sqlite3
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from contextlib import nullcontext
from dataclasses import dataclass
from pathlib import Path

from stream_rate import RateSample, rate_stats
from telemetry import _effort_for_model, _model_base, caption_thread_ids, model_display_name, parse_iso_timestamp, t3_caption


SOURCES = ("auto", "local", "remote")
READ_SCOPE = "orchestration:read"
POLL_SECONDS = 2.0
VIEW_TTL = 8.0
MAX_RESPONSE = 16 * 1024 * 1024
_THREAD_ID = re.compile(r"[a-zA-Z0-9_:-]{1,256}\Z")
_MODEL_ID = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9._:/+-]{0,119}\Z")
_TOKEN_EXCHANGE = "urn:ietf:params:oauth:grant-type:token-exchange"
_BOOTSTRAP = "urn:t3:params:oauth:token-type:environment-bootstrap"
_ACCESS_TOKEN = "urn:ietf:params:oauth:token-type:access_token"


class ConnectError(RuntimeError):
    pass


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def _origin(value: str) -> str:
    try:
        url = urllib.parse.urlsplit(value)
        if (url.scheme == "https" and url.hostname and url.hostname.isascii() and url.username is None
                and url.path in ("", "/") and not url.query and not url.fragment
                and not any(c.isspace() for c in value) and "\\" not in value
                and (url.port is None or url.port > 0)):
            host = f"[{url.hostname}]" if ":" in url.hostname else url.hostname
            return f"https://{host}" + (f":{url.port}" if url.port not in (None, 443) else "")
    except ValueError:
        pass
    raise ConnectError("请输入 T3 Connect HTTPS 环境地址（仅协议和主机）。")


def _env_id(value: str) -> str:
    try:
        return str(uuid.UUID(value))
    except (ValueError, AttributeError, TypeError) as exc:
        raise ConnectError("T3 环境 ID 必须是 UUID。") from exc


class _Blob(ctypes.Structure):
    _fields_ = [("size", win.DWORD), ("bytes", ctypes.c_void_p)]


def _dpapi(data: bytes, entropy: bytes, *, protect: bool) -> bytes:
    crypt = ctypes.WinDLL("crypt32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    func = crypt.CryptProtectData if protect else crypt.CryptUnprotectData
    func.argtypes = (ctypes.POINTER(_Blob), ctypes.c_void_p, ctypes.POINTER(_Blob),
                     ctypes.c_void_p, ctypes.c_void_p, win.DWORD, ctypes.POINTER(_Blob))
    func.restype = win.BOOL
    kernel.LocalFree.argtypes = (ctypes.c_void_p,)
    kernel.LocalFree.restype = ctypes.c_void_p
    buf = ctypes.create_string_buffer(data)
    scope = ctypes.create_string_buffer(entropy)
    consent = _Blob(len(entropy), ctypes.addressof(scope))
    source, output = _Blob(len(data), ctypes.addressof(buf)), _Blob()
    if not func(ctypes.byref(source), None, ctypes.byref(consent), None, None, 1, ctypes.byref(output)):
        raise ConnectError("当前 Windows 用户无法访问挂件的 T3 Connect 授权。")
    try:
        return ctypes.string_at(output.bytes, output.size)
    finally:
        kernel.LocalFree(output.bytes)


@dataclass(frozen=True)
class ConnectConfig:
    origin: str
    environment_id: str
    source: str

    @property
    def entropy(self) -> bytes:
        return f"t3-glass-hud:{self.origin}:{self.environment_id}".encode("ascii")

    @classmethod
    def from_data(cls, data: dict):
        source = data["source"]
        if source not in SOURCES:
            raise ConnectError("无效的 T3 Connect 会话来源选项。")
        return cls(_origin(data["origin"]), _env_id(data["environment_id"]), source)


def _write_config(path: Path, config: ConnectConfig, encrypted: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    pending = path.with_suffix(".tmp")
    pending.write_text(json.dumps({"origin": config.origin, "environment_id": config.environment_id,
                                   "source": config.source, "authorization": encrypted}), encoding="utf-8")
    pending.replace(path)


def connect(path: Path, config: ConnectConfig, secret: str, *, pairing: bool = False) -> None:
    if not 0 < len(secret) <= 4096 or not secret.isascii() or any(c.isspace() for c in secret):
        raise ConnectError("请从标准输入提供 T3 一次性配对码或只读访问令牌。")
    if pairing:
        ec, _, _, _ = _cryptography()
        client = ConnectClient(config, key=ec.generate_private_key(ec.SECP256R1()))
        client.exchange(secret, pairing=True)
    else:
        client = ConnectClient(config, secret)
    client.verify()
    _write_config(path, config, client.sealed_authorization())


def set_source(path: Path, source: str) -> None:
    try:
        data = json.loads(path.read_text("utf-8"))
    except FileNotFoundError as exc:
        raise ConnectError("请先用 connect 配置 T3 Connect。") from exc
    data["source"] = source
    _write_config(path, ConnectConfig.from_data(data), data["authorization"])


def _cryptography():
    try:
        from cryptography.hazmat.primitives import hashes, serialization
        from cryptography.hazmat.primitives.asymmetric import ec, utils
    except ImportError:
        raise ConnectError("T3 Connect 配对需要在挂件所用 Python 中安装 cryptography。") from None
    return ec, hashes, serialization, utils


def _b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).decode("ascii").rstrip("=")


class ConnectClient:
    def __init__(self, config: ConnectConfig, token: str = "", *, key=None, expires_at: float = 0.0):
        self.config = config
        self._token = token
        self._key = key
        self._expires_at = expires_at
        self.persist = None
        self._opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirect())
        self._verified_until = 0.0
        self._catalog_until = 0.0
        self._threads: list[tuple[str, str, str]] = []

    @classmethod
    def from_sealed(cls, config: ConnectConfig, encrypted: str):
        data = json.loads(_dpapi(base64.b64decode(encrypted, validate=True), config.entropy, protect=False))
        key = None
        if data.get("private_key"):
            _, _, serialization, _ = _cryptography()
            key = serialization.load_der_private_key(base64.b64decode(data["private_key"], validate=True), password=None)
        return cls(config, data["token"], key=key, expires_at=data.get("expires_at", 0.0))

    def sealed_authorization(self) -> str:
        data = {"token": self._token}
        if self._key is not None:
            _, _, serialization, _ = _cryptography()
            encoded = self._key.private_bytes(serialization.Encoding.DER, serialization.PrivateFormat.PKCS8,
                                              serialization.NoEncryption())
            data.update(private_key=base64.b64encode(encoded).decode("ascii"), expires_at=self._expires_at)
        return base64.b64encode(_dpapi(json.dumps(data).encode("ascii"), self.config.entropy, protect=True)).decode("ascii")

    def _proof(self, method: str, path: str, token: str | None = None) -> str:
        ec, hashes, _, utils = _cryptography()
        public = self._key.public_key().public_numbers()
        header = {"typ": "dpop+jwt", "alg": "ES256", "jwk": {"kty": "EC", "crv": "P-256",
                  "x": _b64url(public.x.to_bytes(32, "big")), "y": _b64url(public.y.to_bytes(32, "big"))}}
        claims = {"jti": str(uuid.uuid4()), "iat": int(time.time()), "htm": method,
                  "htu": self.config.origin + path.partition("?")[0]}
        if token is not None:
            claims["ath"] = _b64url(hashlib.sha256(token.encode("ascii")).digest())
        message = ".".join(_b64url(json.dumps(obj, separators=(",", ":")).encode("ascii")) for obj in (header, claims))
        signature = self._key.sign(message.encode("ascii"), ec.ECDSA(hashes.SHA256()))
        r, s = utils.decode_dss_signature(signature)
        return message + "." + _b64url(r.to_bytes(32, "big") + s.to_bytes(32, "big"))

    def _request(self, path: str, headers: dict, data: bytes | None = None) -> dict:
        common = {"Accept": "application/json", "x-t3-orchestration-protocol": "2", "User-Agent": "T3GlassHUD/1.11.1"}
        request = urllib.request.Request(self.config.origin + path, data=data, headers={**common, **headers})
        try:
            with self._opener.open(request, timeout=3.5) as response:
                payload = response.read(MAX_RESPONSE + 1)
        except urllib.error.HTTPError as exc:
            if exc.code in (401, 403):
                raise ConnectError("远端 T3 Connect 拒绝了挂件的只读授权。") from None
            raise ConnectError("远端 T3 Connect 当前无法读取会话。") from None
        except (OSError, ValueError):
            raise ConnectError("远端 T3 Connect 当前无法连接。") from None
        if len(payload) > MAX_RESPONSE:
            raise ConnectError("远端 T3 会话投影超过读取大小上限。")
        try:
            data = json.loads(payload)
        except ValueError:
            raise ConnectError("远端 T3 Connect 返回了无法识别的响应。") from None
        if not isinstance(data, dict):
            raise ConnectError("远端 T3 Connect 返回了无法识别的响应。")
        return data

    def _get(self, path: str, *, authorized: bool = True) -> dict:
        headers = {}
        if authorized:
            if self._key is not None:
                headers = {"Authorization": f"DPoP {self._token}", "DPoP": self._proof("GET", path, self._token)}
            else:
                headers["Authorization"] = f"Bearer {self._token}"
        return self._request(path, headers)

    def _verify_environment(self) -> None:
        descriptor = self._get("/.well-known/t3/environment", authorized=False)
        if descriptor.get("environmentId") != self.config.environment_id:
            raise ConnectError("T3 Connect 地址与指定的环境 ID 不匹配。")

    def exchange(self, secret: str, *, pairing: bool) -> None:
        self._verify_environment()
        path = "/oauth/token"
        fields = {"grant_type": _TOKEN_EXCHANGE, "subject_token": secret,
                  "subject_token_type": _BOOTSTRAP if pairing else _ACCESS_TOKEN,
                  "requested_token_type": _ACCESS_TOKEN}
        if pairing:
            fields.update(scope=READ_SCOPE, client_label="T3 Glass HUD",
                          client_device_type="desktop", client_os="Windows")
        reply = self._request(path, {"Content-Type": "application/x-www-form-urlencoded",
                                    "DPoP": self._proof("POST", path)},
                              urllib.parse.urlencode(fields).encode("ascii"))
        token, expires = reply.get("access_token"), reply.get("expires_in")
        if (reply.get("token_type") != "DPoP" or reply.get("scope") != READ_SCOPE
                or not isinstance(token, str) or not token or type(expires) is not int or expires <= 0):
            raise ConnectError("T3 Connect 未签发仅含 orchestration:read 的配对授权。")
        self._token, self._expires_at = token, time.time() + expires

    def verify(self) -> None:
        if self._key is not None and self._expires_at - time.time() <= 120:
            self.exchange(self._token, pairing=False)
            if self.persist:
                self.persist()
        else:
            self._verify_environment()
        session = self._get("/api/auth/session")
        if session.get("authenticated") is not True or session.get("scopes") != [READ_SCOPE]:
            raise ConnectError("请使用仅包含 orchestration:read 的 T3 访问令牌。")
        self._verified_until = time.monotonic() + 30

    def matching_threads(self, caption: str) -> set[str]:
        if time.monotonic() >= self._verified_until:
            self.verify()
        if time.monotonic() >= self._catalog_until:
            shell = self._get("/api/orchestration/shell")
            if not isinstance(shell.get("projects"), list) or not isinstance(shell.get("threads"), list):
                raise ConnectError("远端 T3 Connect 未返回会话索引。")
            projects = {row.get("id"): row["title"].strip() for row in _rows(shell, "projects")
                        if isinstance(row.get("id"), str) and isinstance(row.get("title"), str)}
            self._threads = [(row["id"], row["title"].strip(), projects.get(row.get("projectId"), ""))
                             for row in _rows(shell, "threads")
                             if isinstance(row.get("title"), str) and isinstance(row.get("id"), str)
                             and isinstance(row.get("projectId"), str)
                             and not row.get("deletedAt") and not row.get("archivedAt")]
            self._catalog_until = time.monotonic() + 5
        return self.cached_matches(caption)

    def cached_matches(self, caption: str) -> set[str]:
        return caption_thread_ids(caption, self._threads)

    def metrics(self, thread_id: str) -> dict:
        if not _THREAD_ID.fullmatch(thread_id):
            raise ConnectError("远端 T3 返回了无法识别的会话 ID。")
        if time.monotonic() >= self._verified_until:
            self.verify()
        quoted = urllib.parse.quote(thread_id, safe="")
        payload = self._get(f"/api/orchestration/threads/{quoted}/bounded?deferWork=1&compactTurnItems=1")
        return projection_metrics(payload, self.config.environment_id, thread_id)


def _rows(data: dict, key: str):
    rows = data.get(key)
    return (row for row in rows if isinstance(row, dict)) if isinstance(rows, list) else ()


def _obj(value) -> dict:
    return value if isinstance(value, dict) else {}


def _count(value):
    return value if type(value) is int and value >= 0 else None


def _ordinal(row: dict) -> int:
    return _count(row.get("ordinal")) or 0


def _model(value):
    return value if isinstance(value, str) and _MODEL_ID.fullmatch(value) else None


def projection_metrics(payload: dict, environment: str, thread_id: str) -> dict:
    """Extract readings, model metadata, and state from the selected bounded response."""
    projection = _obj(payload.get("projection"))
    thread = _obj(projection.get("thread"))
    if thread.get("id") != thread_id or thread.get("deletedAt"):
        raise ConnectError("远端 T3 Connect 返回了不同的会话。")
    provider_id = thread.get("activeProviderThreadId")
    providers = _rows(projection, "providerThreads")
    provider = next((p for p in providers if provider_id and p.get("id") == provider_id), {})
    runs = sorted((r for r in _rows(projection, "runs") if r.get("threadId") == thread_id), key=_ordinal)
    run = runs[-1] if runs else {}
    generating = run.get("status") in ("preparing", "starting", "running")
    activity = "working" if generating else "idle"
    if generating and run.get("id"):
        items = list(_rows(projection, "turnItems"))
        items.extend(_obj(row.get("item")) for row in _rows(projection, "visibleTurnItems"))
        current = max((i for i in items if i.get("threadId") == thread_id and i.get("runId") == run["id"]
                       and i.get("providerThreadId") == provider_id), key=_ordinal, default={})
        if current.get("status") == "running":
            if current.get("type") == "reasoning":
                activity = "reasoning"
            elif current.get("type") == "assistant_message" and current.get("streaming") is True:
                activity = "streaming"

    turns = sorted((t for t in _rows(projection, "providerTurns")
                    if provider_id and t.get("providerThreadId") == provider_id
                    and not t.get("promptDropped")), key=_ordinal)
    context = _obj(provider.get("contextUsage"))
    updated = parse_iso_timestamp(context.get("updatedAt")) or 0
    for turn in reversed(turns):
        usage = _obj(turn.get("tokenUsage"))
        stamp = parse_iso_timestamp(usage.get("updatedAt")) or 0
        if _count(usage.get("usedTokens")) is not None and (stamp > updated or "usedTokens" not in context):
            context = {**context, **usage}
            break
    used, maximum = _count(context.get("usedTokens")), _count(context.get("maxTokens"))
    percentage = round(min(100.0, 100.0 * used / maximum), 1) if used is not None and maximum else None
    reported = _obj(run.get("reportedModelSelection"))
    attempts = {a.get("id"): a.get("runId") for a in _rows(projection, "attempts") if a.get("id")}
    run_models = {r["id"]: _model(r.get("executedModel")) or _model(_obj(r.get("reportedModelSelection")).get("model"))
                  for r in runs if r.get("id")}
    executed_model = _model(run.get("executedModel"))
    reported_model = _model(reported.get("model"))
    model = executed_model or reported_model
    latest_turn = turns[-1] if turns else {}
    turn_in_run = bool(run.get("id")) and attempts.get(latest_turn.get("runAttemptId")) == run["id"]
    turn_model = _model(latest_turn.get("model"))
    if not model and (not generating or turn_in_run):
        model = turn_model

    run_selection = _obj(run.get("modelSelection"))
    thread_selection = _obj(thread.get("modelSelection"))
    run_model = _model(run_selection.get("model"))
    thread_model = _model(thread_selection.get("model"))
    selected_model = run_model or thread_model
    thread_selections = ((thread_model, thread_selection.get("options")),)
    if (not generating and _model_base(thread_model) != _model_base(model or run_model)
            and _effort_for_model(thread_model, *thread_selections)):
        selected_model = thread_model
        model = None

    samples = []
    if model:
        for turn in turns:
            turn_model = _model(turn.get("model")) or run_models.get(attempts.get(turn.get("runAttemptId")))
            if turn_model != model or turn.get("status") != "completed":
                continue
            count = _count(_obj(turn.get("turnTokenUsage")).get("outputTokens"))
            start, end = parse_iso_timestamp(turn.get("startedAt")), parse_iso_timestamp(turn.get("completedAt"))
            if count is not None and start is not None and end is not None and end > start:
                samples.append(RateSample(model, count, end - start, end))
    stats = rate_stats(samples, model)
    display_model = model or selected_model
    instance = thread.get("providerInstanceId") or provider.get("providerInstanceId")
    same_provider = (not provider_id or run.get("providerThreadId") in (None, provider_id)) and (
        not instance or run.get("providerInstanceId") in (None, instance)
    )
    # The latest run describes the active request. At idle, a changed selection can supersede it.
    run_is_current = same_provider and (generating or not thread_model or (
        _model_base(thread_model) == _model_base(display_model) and run_model in (None, thread_model)
    ))
    run_selections = (
        (run_model, run_selection.get("options")),
        (executed_model, None),
        (reported_model, None),
        (turn_model if turn_in_run else None, None),
    ) if run_is_current else ()
    selections = run_selections + thread_selections if generating else thread_selections + run_selections
    effort = _effort_for_model(display_model, *selections)
    return {"thread_id": f"{environment}:{thread_id}", "environment_id": environment,
            "provider": _model(provider.get("driver")),
            "model": model_display_name(display_model), "model_id": display_model,
            "model_is_selection": bool(selected_model and not model), "effort": effort,
            "activity_state": activity, "is_generating": generating,
            "used_tokens": used, "max_tokens": maximum, "used_pct": percentage,
            "speed_mode": "last_turn" if samples else "waiting", **stats}


@dataclass(frozen=True)
class Selection:
    caption: str
    environment: str | None = None
    thread_id: str | None = None


@dataclass(frozen=True)
class ConnectView:
    state: str
    local_thread: str | None = None
    active: dict | None = None


class ConnectPoller:
    def __init__(self, path: Path, hub, shutdown: threading.Event, *, start: bool = True, config_lock=nullcontext):
        self.path, self.hub, self.shutdown = path, hub, shutdown
        self.config_lock = config_lock
        self._lock = threading.Lock()
        self._wake = threading.Event()
        self._stamp = None
        self._client = None
        self._enabled = path.is_file()
        self._selection = None
        self._generation = 0
        self._seen_at = self._view_at = 0.0
        self._view = ConnectView("pending")
        try:
            local = hub.state_db_path.with_name("environment-id").read_text("utf-8").strip()
            self.local = _env_id(local)
        except (OSError, ConnectError):
            self.local = None
        if start:
            threading.Thread(target=self._run, daemon=True, name="T3 Connect telemetry").start()

    def view(self, selection: Selection | None) -> ConnectView | None:
        with self._lock:
            now = time.monotonic()
            if selection is not None:
                if selection != self._selection:
                    self._generation += 1
                    self._selection = selection
                    self._view, self._view_at = ConnectView("pending"), now
                    self._wake.set()
                self._seen_at = now
            if not self._selection or now - self._seen_at > VIEW_TTL:
                return None
            env, thread = self._selection.environment, self._selection.thread_id
            if env and env == self.local and thread:
                return ConnectView("local", local_thread=thread) if _THREAD_ID.fullmatch(thread) else ConnectView("missing")
            if not self._enabled:
                return ConnectView("missing") if env and env != self.local else None
            if not (t3_caption(self._selection.caption) or self._selection.thread_id):
                return None
            return self._view if now - self._view_at <= VIEW_TTL else ConnectView("offline")

    def _refresh_config(self) -> None:
        try:
            stamp = self.path.stat().st_mtime_ns
        except FileNotFoundError:
            stamp = None
        if stamp == self._stamp:
            return
        self._client = None
        with self._lock:
            self._enabled = stamp is not None
            self._view, self._view_at = ConnectView("pending"), time.monotonic()
            self._generation += 1
        if stamp is not None:
            data = json.loads(self.path.read_text("utf-8"))
            config = ConnectConfig.from_data(data)
            encrypted = data["authorization"]
            client = ConnectClient.from_sealed(config, encrypted)

            def persist():
                nonlocal encrypted
                with self.config_lock():
                    current = json.loads(self.path.read_text("utf-8"))
                    if current["authorization"] != encrypted:
                        return
                    current_config = ConnectConfig.from_data(current)
                    encrypted = client.sealed_authorization()
                    _write_config(self.path, current_config, encrypted)
                    if current_config == config:
                        self._stamp = self.path.stat().st_mtime_ns

            client.persist = persist
            self._client = client
        self._stamp = stamp

    def _resolve(self, selection: Selection) -> ConnectView:
        client = self._client
        if client is None:
            return ConnectView("offline")
        caption, environment, thread_id = selection.caption, selection.environment, selection.thread_id
        source = client.config.source
        if environment:
            if environment == self.local:
                source = "local"
            elif environment == client.config.environment_id:
                source = "remote"
            else:
                return ConnectView("missing")
            if thread_id:
                if not _THREAD_ID.fullmatch(thread_id):
                    return ConnectView("missing")
                return (ConnectView("local", local_thread=thread_id) if source == "local"
                        else ConnectView("remote", active=client.metrics(thread_id)))
        local = self.hub.caption_threads(caption) if source != "remote" else set()
        if len(local) > 1:
            return ConnectView("ambiguous")
        try:
            remote = client.matching_threads(caption) if source != "local" else set()
        except ConnectError:
            if source != "auto" or not local:
                raise
            if client.cached_matches(caption):
                return ConnectView("ambiguous")
            return ConnectView("local_peer_offline", local_thread=next(iter(local)))
        if len(local) + len(remote) > 1:
            return ConnectView("ambiguous")
        if local:
            return ConnectView("local", local_thread=next(iter(local)))
        if remote:
            return ConnectView("remote", active=client.metrics(next(iter(remote))))
        return ConnectView("missing")

    def _cycle(self) -> None:
        try:
            self._refresh_config()
        except (ConnectError, OSError, ValueError, KeyError, TypeError):
            pass
        with self._lock:
            selection, generation = self._selection, self._generation
            age = time.monotonic() - self._seen_at
        if not selection or age > VIEW_TTL or not (t3_caption(selection.caption) or selection.thread_id):
            return
        try:
            view = self._resolve(selection)
        except (ConnectError, OSError, sqlite3.Error, ValueError, TypeError, OverflowError):
            if self._client:
                self._client._verified_until = self._client._catalog_until = 0.0
            view = ConnectView("offline")
        with self._lock:
            if self._generation == generation:
                self._view, self._view_at = view, time.monotonic()

    def _run(self) -> None:
        while not self.shutdown.is_set():
            self._wake.clear()
            self._cycle()
            self._wake.wait(POLL_SECONDS)
