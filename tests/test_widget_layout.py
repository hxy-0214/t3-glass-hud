"""Optical regressions for the visible HUD. Run with Playwright and local Microsoft Edge."""

import base64
import math
import re
from statistics import median
import threading
import unittest
from pathlib import Path
from urllib.parse import urlsplit
from unittest.mock import Mock

from server import create_http_server

try:
    from playwright.sync_api import sync_playwright
except ImportError:
    sync_playwright = None


@unittest.skipUnless(sync_playwright, "Install Playwright to exercise the Edge layout")
class WidgetLayoutTests(unittest.TestCase):
    def test_live_tokenizer_and_return_to_reported_rate(self):
        fixture = Mock()
        snap = {"active": {"thread_id": "t", "model_id": "m", "is_generating": True,
                           "tok_per_sec": 6, "speed_mode": "last_step", "peak_tok_per_sec": 12},
                "stream_window": {"item": "item", "ended_at": 100, "seconds": 2, "text": " hello" * 90}}
        fixture.snapshot.side_effect = lambda **_: snap
        http, token, _ = create_http_server(fixture)
        thread = threading.Thread(target=http.serve_forever, daemon=True)
        thread.start()
        try:
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch(channel="msedge")
                page = browser.new_page(viewport={"width": 352, "height": 188})
                page.add_init_script("""(() => {
                    const post = Worker.prototype.postMessage;
                    Worker.prototype.postMessage = function(message) {
                        window.sampleWorker = this;
                        post.call(this, message);
                    };
                })();""")
                page.goto(f"http://127.0.0.1:{http.server_port}/?token={token}")
                page.locator("#surface").click()
                page.wait_for_function("document.querySelector('#tps').textContent === '45.0'")
                self.assertEqual(page.locator("#speed-label").inner_text(), "实时估算")
                self.assertIn("90 token", page.locator("#speed").get_attribute("title"))
                self.assertEqual(page.locator("#peak-tps").inner_text(), "12.0")
                page.evaluate("""() => {
                    window.failedWorker = window.sampleWorker;
                    window.failedWorker.dispatchEvent(new Event('error'));
                }""")
                self.assertEqual(page.locator("#tps").text_content(), "6.0")
                self.assertFalse(page.locator("#speed-label").is_visible())
                snap["stream_window"] = {"item": "item", "ended_at": 101, "seconds": 2, "text": " hello" * 80}
                page.wait_for_function("document.querySelector('#tps').textContent === '40.0'")
                self.assertTrue(page.evaluate("window.sampleWorker !== window.failedWorker"))
                snap["stream_window"] = None
                page.wait_for_function("document.querySelector('#tps').textContent === '6.0'")
                self.assertFalse(page.locator("#speed-label").is_visible())
                browser.close()
        finally:
            http.shutdown()
            http.server_close()
            thread.join()

    def test_quota_columns_and_single_corner_owner(self):
        web = Path(__file__).resolve().parents[1] / "web"
        snapshot = {
            "active": {
                "model": "Orchestrator (Neon)",
                "effort": "xHigh",
                "used_pct": 80,
                "used_tokens": 380000,
                "max_tokens": 475000,
                "cached_pct": 94.2,
                "tok_per_sec": 84.2,
                "peak_tok_per_sec": 96.4,
                "avg_tok_per_sec": 68.4,
                "total_output_tokens": 154000,
                "tps_history": [42.0, 58.1, 84.2, 69.4],
                "speed_mode": "last_step",
                "is_generating": True,
                "current_sample": True,
                "last_step_tokens": 421,
                "last_step_duration_sec": 5.0,
            },
            "weekly": {"codex": {"remaining_pct": 0}, "antigravity": {
                "state": "ready", "source": "fixture", "groups": [
                    {"label": "Gemini", "remaining_pct": 100}, {"label": "Claude/GPT", "remaining_pct": 81.4}
                ]}}
        }
        def route(request):
            path = urlsplit(request.request.url).path.lstrip("/")
            if path == "api/snapshot":
                request.fulfill(json=snapshot)
            else:
                request.fulfill(path=web / (path or "index.html"))

        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            for scale in (1, 1.25, 1.5, 2):
                with self.subTest(scale=scale):
                    page = browser.new_page(viewport={"width": 352, "height": 188}, device_scale_factor=scale,
                                            reduced_motion="reduce")
                    try:
                        page.add_init_script("""
                            window.chrome = window.chrome || {};
                            window.chrome.webview = {
                                postMessage() {},
                                addEventListener(type, handler) { window.hostMessage = data => handler({data}); }
                            };
                        """)
                        page.route("http://hud.test/**", route)
                        page.goto("http://hud.test/?token=fixture")
                        # The native host moves only the readings. Its whole surface stays clickable
                        # wherever the current Windows region exposes it.
                        for x, y in [(298, 134), (80, 42), (0, 0)]:
                            rects = page.evaluate("""([x,y]) => {
                                const p = (298-x)/298, py = (134-y)/134;
                                const t = Math.max(0, (py - .30) / .70), k = t*t*(3-2*t);
                                const height = 188-y, radius = height*.5*(1-k) + 28*k;
                                hostMessage({type:'glassClip',x,y,width:352-x,height,radius,smoothing:.60*k,progress:p,px:p,py,expanding:x<298});
                                const rect = id => document.getElementById(id).getBoundingClientRect();
                                return [rect('hud').width,rect('hud').height,rect('surface').left,
                                        rect('surface').top,rect('orbit').left,rect('orbit').top,rect('orbit').width,
                                        document.getElementById('clip-path-d').getAttribute('d')];
                            }""", [x, y])
                            progress = (298-x)/298
                            py = (134-y)/134
                            self.assertEqual(rects[:4], [352, 188, 0, 0])
                            self.assertAlmostEqual(rects[4], x + 5 + 13*progress, delta=.1)
                            self.assertAlmostEqual(rects[5], y + 5 + 7*py, delta=.1)
                            self.assertAlmostEqual(rects[6], 44*(1 + 1.36*py), delta=.1)
                            if x == 298:
                                self.assertEqual(rects[7].count("A27 27"), 4)
                                self.assertNotIn("C", rects[7])
                                self.assertAlmostEqual(page.locator("#clip-path-d").evaluate("p => p.getTotalLength()"),
                                                       54 * math.pi, delta=.05)
                        pad = max(2, math.ceil(2 * scale)) / scale
                        boxes, tip, view_x = page.evaluate("""pad => {
                            const clip = {type:'glassClip',x:0,y:0,width:352,height:188,radius:28,smoothing:.60};
                            hostMessage({...clip,x:pad,y:pad,canvasWidth:352+2*pad,canvasHeight:188+2*pad});
                            const boxes = ['glass-layer', 'rim-layer']
                                .map(id => document.getElementById(id).getAttribute('viewBox').split(' ').map(Number));
                            const tip = document.querySelector('#clip-path-d').getPointAtLength(0);
                            const viewX = document.querySelector('#edge-waves').getBoundingClientRect().left;
                            hostMessage(clip);
                            return [boxes, [tip.x, tip.y], viewX];
                        }""", pad)
                        self.assertEqual(boxes, [[0, 0, 352 + 2 * pad, 188 + 2 * pad]] * 2)
                        self.assertAlmostEqual(tip[0], 307.2 + pad, delta=.001)
                        self.assertAlmostEqual(tip[1], pad, delta=.001)
                        self.assertAlmostEqual(view_x, pad, delta=.02)
                        page.keyboard.press("Tab")
                        page.keyboard.press("Space")
                        page.locator("#agy-groups b").first.wait_for()
                        geometry = page.evaluate("""() => {
                            const css = id => getComputedStyle(document.getElementById(id));
                            const rows = [...document.querySelectorAll('.bucket')].map(row =>
                                [...row.children].map(e => {
                                    const r = e.getBoundingClientRect();
                                    return {left:r.left, right:r.right, height:r.height, center:(r.top + r.bottom)/2};
                                }));
                            const nativeRadius = css('hud').borderRadius;
                            const nativeBg = css('hud').backgroundColor;
                            const glassFillD = document.getElementById('glass-fill').getAttribute('d') || '';
                            const rimBevelD = document.getElementById('rim-bevel').getAttribute('d') || '';
                            const rimD = document.getElementById('rim-specular').getAttribute('d') || '';
                            const sheenD = document.getElementById('glass-sheen').getAttribute('d');
                            const causticD = document.getElementById('glass-caustic').getAttribute('d');
                            const clipD = document.getElementById('clip-path-d').getAttribute('d') || '';
                            const peak = document.getElementById('peak-tps').textContent;
                            const avg = document.getElementById('avg-tps').textContent;
                            const totalOut = document.getElementById('total-out').textContent;
                            const tag = document.getElementById('model-tag').textContent;
                            const flow = document.getElementById('hud').dataset.flow;
                            const flowShellClip = css('edge-waves').clipPath;
                            const blurClip = css('blur-core').clipPath;
                            const rimClip = document.querySelector('#rim-specular').parentElement.getAttribute('clip-path');
                            const canvas = document.getElementById('edge-waves');
                            const buffer = [canvas.tagName, canvas.width, canvas.height];
                            const phase = [window.__hudEdge.orbitPhase, window.__hudEdge.breathPhase];
                            const vs = getComputedStyle(document.querySelector('.gauge-well'), '::after');
                            const hs = getComputedStyle(document.querySelector('.speed-well'), '::after');
                            const dividers = [[vs.top, vs.bottom, vs.backgroundImage], [hs.left, hs.right, hs.backgroundImage]];
                            const label = document.getElementById('speed-label').textContent;
                            const tps = document.getElementById('tps').textContent;
                            const clipped = [...document.querySelectorAll('#model, .throughput-row, .quota-name, .bucket b')]
                                .filter(e => e.scrollWidth > e.clientWidth + 1).map(e => e.textContent);
                            document.documentElement.classList.remove('native');
                            return {rows,nativeRadius,nativeBg,previewRadius:css('hud').borderRadius,
                                    outline:css('surface').outlineStyle,focus:css('percent').textDecorationLine,
                                    glassFillD,rimBevelD,rimD,sheenD,causticD,clipD,peak,avg,totalOut,tag,
                                    flow,flowShellClip,blurClip,rimClip,buffer,phase,dividers,label,tps,clipped};
                        }""")
                        self.assertEqual(len(geometry["rows"]), 3)
                        first = geometry["rows"][0]
                        for row in geometry["rows"]:
                            self.assertEqual(len(row), 3)
                            self.assertAlmostEqual(row[0]["left"], first[0]["left"], delta=.1)
                            self.assertAlmostEqual(row[1]["left"], first[1]["left"], delta=.1)
                            self.assertAlmostEqual(row[1]["right"], first[1]["right"], delta=.1)
                            self.assertGreaterEqual(row[1]["right"] - row[1]["left"], 48)
                            self.assertGreaterEqual(row[1]["height"], 8.0)
                            self.assertAlmostEqual(row[2]["right"], first[2]["right"], delta=.1)
                            self.assertLessEqual(row[2]["right"], 340.1)
                            for cell in row:
                                self.assertAlmostEqual(cell["center"], row[2]["center"], delta=.55)
                        self.assertEqual(geometry["nativeRadius"], "0px")
                        self.assertEqual(geometry["nativeBg"], "rgba(0, 0, 0, 0)")
                        self.assertEqual(geometry["previewRadius"], "0px")
                        self.assertEqual(geometry["outline"], "none")
                        self.assertIn("underline", geometry["focus"])
                        outline = geometry["clipD"]
                        self.assertTrue(outline.startswith("M307.2 0 C") and outline.endswith(" Z"))
                        self.assertEqual(outline.count("C"), 8)
                        self.assertEqual(outline.count("A28 28"), 4)
                        for d_key in ("glassFillD", "rimBevelD", "rimD", "sheenD", "causticD"):
                            self.assertEqual(geometry[d_key], outline)
                        self.assertTrue(geometry["blurClip"].startswith('path('))
                        self.assertEqual(geometry["flowShellClip"], "none")
                        self.assertEqual(geometry["rimClip"], "url(#hud-squircle-clip)")
                        self.assertEqual(geometry["buffer"], ["CANVAS", round(352 * scale), round(188 * scale)])
                        for (start, end, gradient), minimum in zip(geometry["dividers"], (14, 12)):
                            self.assertGreaterEqual(float(start.removesuffix("px")), minimum)
                            self.assertGreaterEqual(float(end.removesuffix("px")), minimum)
                            self.assertRegex(gradient, r"^linear-gradient.*rgba\(0, 0, 0, 0\) 0%.*rgba\(0, 0, 0, 0\) 100%\)$")
                        self.assertEqual(geometry["flow"], "active")
                        self.assertEqual(geometry["phase"], [.18, .25])
                        page.wait_for_timeout(75)
                        self.assertEqual(page.evaluate("[window.__hudEdge.orbitPhase, window.__hudEdge.breathPhase]"),
                                         geometry["phase"])
                        self.assertEqual((geometry["label"], geometry["tps"]), ("预警", "84.2"))
                        self.assertEqual(geometry["peak"], "96.4")
                        self.assertEqual(geometry["avg"], "68.4")
                        self.assertEqual(geometry["totalOut"], "154k")
                        self.assertEqual(geometry["tag"], "xHigh")
                        self.assertEqual(geometry["clipped"], [])
                    finally:
                        page.close()
            browser.close()

    def test_model_capsule_tracks_only_current_effort_for_each_source(self):
        snapshot = {"active": None}
        cases = (
            (None, "GPT-6.2-Astra", "Max", False, "reasoning", "思考中"),
            ("local_peer_offline", "GPT-6.2-Sol", "xHigh", False, "working", "执行中"),
            ("local", "Orchestrator (Carbon)", "High", True, "working", "执行中"),
            ("remote", "GPT-6.2-Astra", "Max", False, "reasoning", "思考中"),
            ("remote", "GPT-6.2-Sol", None, False, "working", "执行中"),
            ("local_peer_offline", "Orchestrator (Carbon)", None, True, "working", "执行中"),
        )
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            page = browser.new_page(viewport={"width": 352, "height": 188}, reduced_motion="reduce")
            self.routed(page, snapshot)
            page.locator("#surface").click()
            tag = page.locator("#model-tag")
            for source, model, effort, worker, activity, status in cases:
                with self.subTest(source=source, model=model, effort=effort):
                    snapshot.update(connect_state=source, active={
                        "model": model, "effort": effort, "is_generating": True, "activity_state": activity,
                        "worker_model": "gemini-flash-worker-agy" if worker else None,
                        "model_tag": "远端",
                    })
                    page.wait_for_function("""([model, effort]) =>
                        document.querySelector('#model').textContent === model &&
                        document.querySelector('#model-tag').textContent === effort""",
                        arg=[model + (" · Flash" if worker else ""), effort or ""])
                    self.assertEqual(tag.is_visible(), bool(effort))
                    self.assertEqual(tag.evaluate("el => el.getClientRects().length"), bool(effort))
                    self.assertEqual(page.locator("#speed-label").inner_text(), status)
            snapshot.update(connect_state="offline", active=None)
            page.wait_for_function("document.querySelector('#model').textContent === '远端连接不可用'")
            self.assertFalse(tag.is_visible())
            browser.close()

    @staticmethod
    def routed(page, snapshot):
        web = Path(__file__).resolve().parents[1] / "web"

        def route(request):
            path = urlsplit(request.request.url).path.lstrip("/")
            if path == "api/snapshot":
                request.fulfill(json=snapshot)
            else:
                request.fulfill(path=web / (path or "index.html"))

        page.route("http://hud.test/**", route)
        page.goto("http://hud.test/?token=fixture")

    @staticmethod
    def compact_arc_pixel_angles(page):
        page.evaluate("__hudEdge.setPhase(.15, .25)")
        hud = page.locator("#hud")
        box = hud.bounding_box()
        assert box["width"] == box["height"] == 54
        level = page.locator("#orbit .level")
        dot = page.locator("#index-mark .arc-dot")
        images = [hud.screenshot(omit_background=True)]
        try:
            dot.evaluate("e => e.style.visibility = 'hidden'")
            images.append(hud.screenshot(omit_background=True))
            level.evaluate("e => e.style.visibility = 'hidden'")
            images.append(hud.screenshot(omit_background=True))
        finally:
            dot.evaluate("e => e.style.removeProperty('visibility')")
            level.evaluate("e => e.style.removeProperty('visibility')")
        return page.evaluate("""async ({pngs, box}) => {
            const [full, noDot, rail] = await Promise.all(pngs.map(async png => {
                const img = new Image(); img.src = 'data:image/png;base64,' + png;
                await img.decode();
                const ctx = new OffscreenCanvas(img.width, img.height).getContext('2d');
                ctx.drawImage(img, 0, 0);
                return ctx.getImageData(0, 0, img.width, img.height);
            }));
            const arc = document.querySelector('#arc');
            const matrix = arc.getScreenCTM(), scale = rail.width / box.width;
            const cx = (22 * (matrix.a + matrix.c) + matrix.e - box.x) * scale;
            const cy = (22 * (matrix.b + matrix.d) + matrix.f - box.y) * scale;
            const r = arc.r.baseVal.value * Math.hypot(matrix.a, matrix.b) * scale;
            const diff = (a, b, i) => Math.max(...[0, 1, 2].map(c => Math.abs(a.data[i+c] - b.data[i+c])));
            const ringSignal = deg => {
                const theta = deg * Math.PI / 180;
                const x = Math.floor(cx + r * Math.sin(theta));
                const y = Math.floor(cy - r * Math.cos(theta));
                return diff(noDot, rail, 4 * (y * rail.width + x));
            };
            // The dash has a round cap. Measure its raster edge before the start cap,
            // then subtract the cap's angular extension to recover the dash endpoint.
            const threshold = ringSignal(335) * .2;
            let capEdge = 335;
            if (threshold > 10) {
                while (capEdge < 353 && ringSignal(capEdge) >= threshold) capEdge += .25;
            }
            const cap = 360 / Math.PI * Math.asin(parseFloat(getComputedStyle(arc).strokeWidth) / (4 * arc.r.baseVal.value));
            let dx = 0, dy = 0, weight = 0;
            for (let y = 0; y < full.height; y++) for (let x = 0; x < full.width; x++) {
                const w = diff(full, noDot, 4 * (y * full.width + x));
                dx += w * (x + .5 - cx); dy += w * (y + .5 - cy); weight += w;
            }
            const dotAngle = weight ? (Math.atan2(dx, -dy) * 180 / Math.PI + 360) % 360 : null;
            return [capEdge - cap, dotAngle, capEdge];
        }""", {"pngs": [base64.b64encode(img).decode() for img in images], "box": box})

    def test_context_arc_and_index_share_one_usage_on_every_frame(self):
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            page = browser.new_page(viewport={"width": 352, "height": 188}, device_scale_factor=2)
            page.clock.install()
            page.clock.pause_at(page.evaluate("Date.now()") + 1000)
            active = {"thread_id": "first", "model_id": "model", "used_pct": 95}
            self.routed(page, {"active": active})

            def reading(usage):
                label = "—" if usage is None else f"{usage}%"
                page.wait_for_function("label => document.querySelector('#percent').textContent === label",
                                       arg=label, polling=20)
                return page.evaluate("""() => {
                    const arc = getComputedStyle(document.querySelector('#arc'));
                    const index = document.querySelector('#index-mark');
                    return [parseFloat(arc.strokeDashoffset), index.transform.baseVal.getItem(0).angle,
                        arc.visibility, getComputedStyle(index).visibility, arc.transitionProperty];
                }""")

            def update(usage, **scope):
                active.update(used_pct=usage, **scope)
                page.evaluate("document.dispatchEvent(new Event('visibilitychange'))")
                return reading(usage)

            self.assertEqual(reading(95)[:4], [5, 342, "visible", "visible"])
            arc_angle, dot_angle, cap_edge = self.compact_arc_pixel_angles(page)
            print(f"\nCompact 95%: dashoffset=5; rotation=342°; pixel arc={arc_angle:.2f}° "
                  f"(cap edge={cap_edge:.2f}°); pixel dot={dot_angle:.2f}°")
            self.assertAlmostEqual(arc_angle, 342, delta=2)
            self.assertAlmostEqual(dot_angle, 342, delta=1)
            self.assertEqual(update(23)[:2], [5, 342])
            for _ in range(10):
                page.clock.run_for(16)
                offset, rotation, *_ = reading(23)
                self.assertTrue(5 < offset < 77)
                self.assertAlmostEqual(rotation, 3.6 * (100 - offset), delta=.001)
            page.clock.run_for(176)
            offset, rotation, *_ = reading(23)
            self.assertEqual(offset, 77)
            self.assertAlmostEqual(rotation, 82.8, delta=.001)
            self.assertEqual(update(43)[:1], [77])
            page.clock.run_for(64)
            self.assertTrue(57 < reading(43)[0] < 77)
            self.assertEqual(update(95, thread_id="second")[:4], [5, 342, "visible", "visible"])
            self.assertEqual(update(41)[:2], [5, 342])
            page.clock.run_for(64)
            self.assertTrue(5 < reading(41)[0] < 59)
            self.assertEqual(update(None)[:4], [100, 0, "hidden", "hidden"])
            self.assertEqual(update(95)[:2], [5, 342])
            self.assertEqual(update(39)[:2], [5, 342])
            page.emulate_media(reduced_motion="reduce")
            page.wait_for_function("parseFloat(document.querySelector('#arc').style.strokeDashoffset) === 61",
                                   polling=20)
            self.assertEqual(update(95), [5, 342, "visible", "visible", "none"])
            page.clock.run_for(320)
            self.assertEqual(reading(95), [5, 342, "visible", "visible", "none"])
            browser.close()

    def test_quota_warning_boundaries_for_both_providers(self):
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            page = browser.new_page(viewport={"width": 352, "height": 188}, reduced_motion="reduce")
            codex = {"remaining_pct": 0}
            agy = {"label": "Gemini", "remaining_pct": 0}
            self.routed(page, {"active": {"used_pct": 38}, "weekly": {
                "codex": codex, "antigravity": {"groups": [agy]},
            }})
            page.locator("#surface").click()
            for value, label in [(0, "0%"), (15, "15%"), (15.1, "15.1%"), (None, "—")]:
                codex["remaining_pct"] = agy["remaining_pct"] = value
                page.wait_for_function("""label => ['#codex-quota b', '#agy-groups b'].every(
                    s => document.querySelector(s)?.textContent === label)""", arg=label)
                rows = page.locator(".bucket").evaluate_all("""rows => rows.map(row => {
                    const track = row.querySelector('.track'), fill = track.firstElementChild;
                    const css = getComputedStyle(track);
                    return [row.dataset.low, track.dataset.low, track.hasAttribute('data-value'),
                        fill.style.width, fill.getBoundingClientRect().width, getComputedStyle(fill).backgroundImage,
                        css.borderTopColor, css.backgroundColor, getComputedStyle(row.querySelector('b')).color];
                })""")
                warm = value is not None and value <= 15
                for (row_low, track_low, known, width, px, gradient, border, background, text) in rows:
                    with self.subTest(value=value):
                        self.assertEqual((row_low, track_low), (str(warm).lower(),) * 2)
                        self.assertEqual(known, value is not None)
                        self.assertEqual(width, f"{value or 0}%")
                        self.assertEqual(px > 0, bool(value))
                        self.assertEqual(gradient, "linear-gradient(90deg, rgb(249, 115, 22), rgb(244, 63, 94))" if warm
                                         else "linear-gradient(90deg, rgb(96, 165, 250) 0%, rgb(147, 197, 253) 52%, rgb(186, 230, 253) 100%)")
                        self.assertEqual((border, background, text),
                                         ("rgba(251, 113, 133, 0.52)", "rgba(244, 63, 94, 0.14)", "rgb(253, 164, 175)") if warm
                                         else ("rgba(255, 255, 255, 0.13)", "rgba(255, 255, 255, 0.09)", "rgba(248, 250, 252, 0.96)"))
            browser.close()

    def test_expanded_squircle_has_continuous_curvature_at_each_join(self):
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            page = browser.new_page(viewport={"width": 352, "height": 188}, reduced_motion="reduce")
            self.routed(page, {})
            page.locator("#surface").click()
            outline = page.locator("#clip-path-d").get_attribute("d")
            browser.close()

        def curvature(points):
            p0, p1, p2, _ = points
            dx, dy = (3 * (b - a) for a, b in zip(p0, p1))
            ddx, ddy = (6 * (c - 2 * b + a) for a, b, c in zip(p0, p1, p2))
            return abs(dx * ddy - dy * ddx) / math.hypot(dx, dy) ** 3

        shoulders = 0
        edge_errors, arc_errors = [], []
        for command, data in re.findall(r"([MLCAZ])([^MLCAZ]*)", outline):
            values = list(map(float, data.split()))
            if command == "C":
                points = [previous, *zip(values[::2], values[1::2])]
                edge, arc = (points[::-1], points) if prior_command == "A" else (points, points[::-1])
                edge_errors.append(curvature(edge))
                arc_errors.append(abs(curvature(arc) - 1 / 28))
                shoulders += 1
            if command == "A":
                self.assertEqual(values[:2], [28, 28])
            previous, prior_command = values[-2:], command
        self.assertEqual(shoulders, 8)
        self.assertEqual(max(edge_errors), 0)
        self.assertLess(max(arc_errors), 1e-4)
        print(f"\nG2 residuals: straight={max(edge_errors):.12g}, arc={max(arc_errors):.12g} DIP^-1")
        native = Path(__file__).resolve().parents[1] / "host" / "T3GlassHud.cs"
        self.assertIn(".75 * r * t * (1 + t * t)", native.read_text(encoding="utf-8"))

    def test_morph_keyframes_and_reversal_keep_the_readings_continuous(self):
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            page = browser.new_page(viewport={"width": 352, "height": 188})
            page.add_init_script("""(() => {
                let now = 0, next = 0;
                const frames = new Map();
                performance.now = () => now;
                requestAnimationFrame = fn => { frames.set(++next, fn); return next; };
                cancelAnimationFrame = id => frames.delete(id);
                window.morphTick = ms => {
                    now += ms;
                    const pending = [...frames.values()];
                    frames.clear();
                    pending.forEach(fn => fn(now));
                };
                window.readMorph = () => {
                    const hud = document.querySelector('#hud');
                    const css = getComputedStyle(hud);
                    const dip = name => parseFloat(css.getPropertyValue('--clip-' + name));
                    const value = name => +css.getPropertyValue('--' + name);
                    return [dip('width'), dip('height'), value('orbit-opacity'), value('mid-dots'),
                            value('primary-reveal'), value('secondary-reveal'),
                            +getComputedStyle(document.querySelector('#morph-dots')).opacity];
                };
                window.edgeBuffer = () => {
                    const canvas = document.querySelector('#edge-waves');
                    return [canvas.width, canvas.height];
                };
            })();""")
            self.routed(page, {})
            self.assertEqual(page.evaluate("readMorph()"), [54, 54, 1, 0, 0, 0, 0])
            self.assertEqual(page.evaluate("edgeBuffer()"), [54, 54])
            for keyframe in (70, 132):
                with self.subTest(keyframe=keyframe):
                    opened, reversed_frame, moving_buffers = page.evaluate("""ms => {
                        const click = () => document.querySelector('#surface').click();
                        click(); morphTick(ms);
                        const opened = readMorph();
                        const buffer = edgeBuffer();
                        click(); morphTick(0);
                        const reversed = readMorph();
                        morphTick(12);
                        return [opened, reversed, [buffer, edgeBuffer()]];
                    }""", keyframe)
                    self.assertEqual(moving_buffers, [[352, 188], [352, 188]])
                    w, h, orbit, dots, primary, secondary, _ = opened
                    self.assertEqual((primary, secondary), (0, 0))
                    if keyframe == 70:
                        self.assertAlmostEqual(w / h, 3, delta=.08)
                        self.assertEqual((orbit, dots), (0, 0))
                    else:
                        self.assertTrue(72 < h < 150)
                        self.assertGreater(orbit, .99)
                        self.assertEqual(dots, 1)
                    self.assertEqual(reversed_frame[:3], opened[:3])
                    self.assertEqual(reversed_frame[3], 0)
                    self.assertEqual(reversed_frame[4:6], opened[4:6])
                    self.assertAlmostEqual(reversed_frame[6], opened[6], delta=.01)
                    self.assertEqual(page.evaluate("() => { morphTick(250); return readMorph(); }"),
                                     [54, 54, 1, 0, 0, 0, 0])
                    self.assertEqual(page.evaluate("edgeBuffer()"), [54, 54])
            self.assertEqual(page.evaluate("""() => {
                document.querySelector('#surface').click(); morphTick(330); return readMorph();
            }"""), [352, 188, 1, 0, 1, 1, 0])
            page.emulate_media(reduced_motion="reduce")
            self.assertEqual(page.evaluate("() => { document.querySelector('#surface').click(); return readMorph(); }"),
                             [54, 54, 1, 0, 0, 0, 0])
            browser.close()

    def test_expanded_edge_color_four_dip_inside_each_side(self):
        points = ([(x, y) for x in range(48, 305, 4) for y in (4, 183)]
                  + [(x, y) for y in range(48, 141, 4) for x in (4, 347)])
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            for state, activity, used, channels, lower in (
                ("thinking", "reasoning", 52, (2, 1), 32),
                ("streaming", "streaming", 64, (1, 0), 45),
            ):
                with self.subTest(state=state):
                    page = browser.new_page(viewport={"width": 352, "height": 188},
                                            device_scale_factor=2, reduced_motion="reduce")
                    self.routed(page, {"active": {"used_pct": used, "activity_state": activity,
                                                "is_generating": True}})
                    page.add_style_tag(content="html { background: #22262c; }")
                    page.wait_for_function("state => window.__hudEdge.state === state", arg=state)
                    page.locator("#surface").click()
                    readings = []
                    for phase in (.15, .44, .73):
                        page.evaluate("phase => window.__hudEdge.setPhase(phase, .25)", phase)
                        png = base64.b64encode(page.screenshot()).decode("ascii")
                        colors, alpha = page.evaluate("""async ([png, points]) => {
                            const image = new Image(); image.src = 'data:image/png;base64,' + png;
                            await image.decode();
                            const card = new OffscreenCanvas(352, 188).getContext('2d');
                            card.drawImage(image, 0, 0, 352, 188);
                            const edge = document.querySelector('#edge-waves').getContext('2d');
                            return [points.map(([x,y]) => Array.from(card.getImageData(x,y,1,1).data)),
                                    [94,15].map(y => edge.getImageData(352,2*y,1,1).data[3])];
                        }""", [png, points])
                        self.assertEqual(alpha, [0, 0])
                        readings.extend(color[channels[0]] - color[channels[1]] for color in colors)
                    # Dark valleys occupy more of the new gradient. Verify the
                    # median keeps its hue and that the brighter quarter is saturated.
                    quarter = sorted(readings)[3 * len(readings) // 4]
                    self.assertGreaterEqual(median(readings), 20)
                    self.assertGreaterEqual(quarter, lower)
                    page.close()
            browser.close()

    def test_flat_sparklines_paint_the_gradient_at_midpoint(self):
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            for history in ([0], [8], [40, 40]):
                with self.subTest(history=history):
                    page = browser.new_page(viewport={"width": 352, "height": 188}, reduced_motion="reduce",
                                            device_scale_factor=2)
                    self.routed(page, {"active": {"tps_history": history, "tok_per_sec": history[-1]}})
                    page.locator("#surface").click()
                    page.wait_for_function("document.querySelector('#trend').getTotalLength() > 0")
                    line = page.locator("#trend")
                    d = line.get_attribute("d")
                    self.assertRegex(d, r"^M2\.00 ([\d.]+) C[\d.]+ \1 [\d.]+ \1 204\.00 \1$")
                    x, y = line.evaluate("""p => {
                        const mid = p.getPointAtLength(p.getTotalLength() / 2).matrixTransform(p.getScreenCTM());
                        return [Math.floor(mid.x * devicePixelRatio), Math.floor(mid.y * devicePixelRatio)];
                    }""")

                    def pixel():
                        png = base64.b64encode(page.screenshot()).decode("ascii")
                        return page.evaluate("""async ([png,x,y]) => {
                            const image = new Image(); image.src = 'data:image/png;base64,' + png;
                            await image.decode();
                            const ctx = new OffscreenCanvas(image.width,image.height).getContext('2d');
                            ctx.drawImage(image,0,0);
                            return Array.from(ctx.getImageData(x,y,1,1).data.slice(0,3));
                        }""", [png, x, y])

                    stroked = pixel()
                    line.evaluate("p => p.style.stroke = 'none'")
                    self.assertGreater(max(abs(a-b) for a, b in zip(stroked, pixel())), 35)
                    page.close()
            browser.close()

    def test_sparkline_remembers_each_settled_speed_mode(self):
        active = {"thread_id": "t", "model_id": "m", "speed_mode": "last_turn",
                  "tps_history": [12, 14], "tok_per_sec": 14, "sample_ended_at": 100}
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            page = browser.new_page(viewport={"width": 352, "height": 188}, reduced_motion="reduce")
            self.routed(page, {"active": active})
            page.locator("#surface").click()
            for mode, history, end in [("last_turn", [12, 14], 100), ("last_step", [60, 72], 102),
                                       ("last_turn", [12, 14, 24], 104)]:
                active.update(speed_mode=mode, tps_history=history, tok_per_sec=history[-1], sample_ended_at=end)
                page.wait_for_function("rate => document.querySelector('#tps').textContent === rate",
                                       arg=f"{history[-1]:.1f}")
            d = page.locator("#trend").get_attribute("d")
            segments = re.split(r" C", d)
            self.assertEqual(len(segments), 5)
            heights = [float(segment.split()[-1]) for segment in segments]
            for height, rate in zip(heights, [12, 14, 60, 72, 24]):
                self.assertAlmostEqual((heights[0] - height) / (heights[0] - heights[3]), (rate - 12) / 60,
                                       delta=.003)
            browser.close()

    def test_state_palette_and_flow_in_both_shapes(self):
        cases = [
            ("standby", None, None, "e2e8f0 cbd5e1 94a3b8", "e2e8f0 cbd5e1 94a3b8", "94a3b8 cbd5e1 e2e8f0",
             "94a3b8 cbd5e1 e2e8f0", .10),
            ("idle", 38, "idle", "e0f2fe 93c5fd 38bdf8", "f0f9ff 93c5fd 38bdf8", "60a5fa 7dd3fc bae6fd",
             "60a5fa 93c5fd bae6fd", .24),
            ("thinking", 52, "reasoning", "f5d0fe a78bfa 60a5fa", "f5f3ff c084fc 38bdf8", "38bdf8 818cf8 c084fc",
             "38bdf8 818cf8 c4b5fd", .42),
            ("streaming", 64, "streaming", "ecfeff 34d399 38bdf8", "ecfeff 5eead4 38bdf8", "38bdf8 2dd4bf 34d399",
             "38bdf8 2dd4bf 6ee7b7", .62),
            ("warning", 87, "working", "fef3c7 fbbf24 fb923c", "fef9c3 fbbf24 f97316", "f97316 fbbf24 fde68a",
             "f59e0b fbbf24 fde68a", .56),
            ("critical", 95, "streaming", "ffe4e6 fb7185 f43f5e", "ffe4e6 fb7185 f43f5e", "fb923c fb7185 fda4af",
             "fb923c fb7185 fda4af", .64),
        ]
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            page = browser.new_page(viewport={"width": 352, "height": 188}, reduced_motion="reduce",
                                    device_scale_factor=2)
            snapshot = {"weekly": {"codex": {"remaining_pct": 15}, "antigravity": {"groups": [
                {"label": "Gemini", "remaining_pct": 100}, {"label": "Claude/GPT", "remaining_pct": 15.1},
            ]}}}
            self.routed(page, snapshot)
            page.locator('#agy-groups .track > i').first.wait_for(state='attached')
            edge_pixels = {}
            for name, usage, activity, accent_hex, arc_hex, spark_hex, bar_hex, caustic in cases:
                with self.subTest(state=name):
                    snapshot["active"] = None if usage is None else {
                        "thread_id": "sample", "model_id": "model", "used_pct": usage, "activity_state": activity,
                        "is_generating": activity != "idle", "tok_per_sec": 84.2,
                    }
                    for shape in ("circle", "panel"):
                        page.wait_for_function("state => window.__hudEdge.state === state", arg=name)
                        page.wait_for_function("shape => window.__hudEdge.shape === shape", arg=shape)
                        style, palette, stats, inhale, exhale = page.evaluate(r'''() => {
                            const dot = getComputedStyle(document.querySelector('#speed-label'), '::before');
                            const style = {
                                arc: [...document.querySelectorAll('#arc-grad stop')].map(e => getComputedStyle(e).stopColor),
                                spark: [...document.querySelectorAll('#spark-stroke stop')].map(e => getComputedStyle(e).stopColor),
                                area: [...document.querySelectorAll('#spark-area-grad stop')].map(e => getComputedStyle(e).stopColor),
                                tip: getComputedStyle(document.querySelector('#trend-tip')).fill,
                                index: getComputedStyle(document.querySelector('#index-mark .arc-dot')).fill,
                                dot: dot.backgroundImage,
                                dotSize: [dot.width, dot.height],
                                causticStops: [...document.querySelectorAll('#glass-caustic-br stop')]
                                    .map(e => [e.getAttribute('offset'), +getComputedStyle(e).stopOpacity, getComputedStyle(e).stopColor]),
                                caustic: +getComputedStyle(document.querySelector('#glass-caustic')).opacity,
                                bars: [...document.querySelectorAll('.track > i')]
                                    .map(e => getComputedStyle(e).backgroundImage),
                            };
                            const swatch = new OffscreenCanvas(1, 1).getContext('2d');
                            const hex = color => {
                                swatch.fillStyle = color;
                                swatch.fillRect(0, 0, 1, 1);
                                return Array.from(swatch.getImageData(0, 0, 1, 1).data.slice(0, 3),
                                    n => n.toString(16).padStart(2, '0')).join('');
                            };
                            const palette = [...style.arc, ...style.spark, ...style.area, style.tip].map(hex);
                            const colors = gradient => (gradient.match(/(?:rgb|oklab)\([^)]*\)/g) || []).map(hex);
                            style.bars = style.bars.map(colors);
                            style.dotColors = colors(style.dot);
                            style.causticStops = style.causticStops.map(([offset, opacity, color]) => [offset, opacity, hex(color)]);
                            const canvas = document.querySelector('#edge-waves');
                            const context = canvas.getContext('2d');
                            const pixels = () => context.getImageData(0, 0, canvas.width, canvas.height).data;
                            const sumAlpha = data => {
                                let sum = 0;
                                for (let i = 3; i < data.length; i += 4) sum += data[i];
                                return sum;
                            };
                            window.__hudEdge.setPhase(.18, .25);
                            const data = pixels();
                            const totals = [0, 0, 0, 0];
                            for (let i = 0; i < data.length; i += 4) {
                                const alpha = data[i+3];
                                if (alpha <= 12) continue;
                                totals[3] += alpha;
                                for (let j = 0; j < 3; j++) totals[j] += data[i+j] * alpha;
                            }
                            window.__hudEdge.setPhase(.18, .75);
                            const exhale = sumAlpha(pixels());
                            window.__hudEdge.setPhase(null, null);
                            return [style, palette, totals.map((n, i) => i === 3 ? n : n / (totals[3] || 1)),
                                sumAlpha(data), exhale];
                        }''')
                        edge_pixels[name, shape] = stats
                        self.assertEqual(style["index"], style["arc"][0])
                        self.assertAlmostEqual(style["caustic"], caustic, places=2)
                        a, b, c = accent_hex.split()
                        self.assertEqual(len({a, b, c}), 3)
                        self.assertEqual(style["causticStops"], [["0%", .90, a], ["18%", .42, b],
                                                                 ["48%", .08, c], ["100%", 0, c]])
                        self.assertTrue(style["dot"].startswith("radial-gradient(circle at 32% 30%, "))
                        self.assertEqual(style["dotColors"], [a, b, c])
                        self.assertEqual(style["dotSize"], ["5px", "5px"])
                        if name in ("warning", "critical"):
                            self.assertIn("oklab", style["dot"])
                        if name == "standby":
                            self.assertEqual((inhale, exhale), (0, 0))
                        else:
                            self.assertGreater(exhale, 0)
                            self.assertGreaterEqual(inhale, 1.7 * exhale)
                        start, mid, end = spark_hex.split()
                        self.assertEqual(palette, [*arc_hex.split(), start, mid, end, end, mid, start, end])
                        self.assertEqual(style["bars"], [["f97316", "f43f5e"], bar_hex.split(), bar_hex.split()])
                        if activity == "reasoning":
                            self.assertEqual(page.locator("#speed-label").text_content(), "思考中")
                        if activity == "working":
                            self.assertEqual(page.locator("#speed-label").text_content(), "执行中")
                        page.locator("#surface").click()
            for shape in ("circle", "panel"):
                self.assertEqual(edge_pixels["standby", shape], [0, 0, 0, 0])
                idle, thinking, streaming = [edge_pixels[state, shape] for state in ("idle", "thinking", "streaming")]
                self.assertGreater(idle[2] - idle[1], 25)
                self.assertGreater(thinking[2] - thinking[1], 35)
                self.assertGreater(thinking[0] - thinking[1], 4)
                self.assertGreater(streaming[1] - streaming[0], 35)
                self.assertGreater(streaming[3], 2 * idle[3])
            browser.close()

    def test_sparkline_keeps_rates_across_worker_flight_item_change_and_settlement(self):
        snapshot = {"active": {"thread_id": "t", "model_id": "m", "used_pct": 64,
                               "is_generating": True, "activity_state": "streaming",
                               "tok_per_sec": 8, "tps_history": [8], "sample_ended_at": 90}}
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            page = browser.new_page(viewport={"width": 352, "height": 188}, reduced_motion="reduce")
            page.add_init_script("""(() => {
                const post = Worker.prototype.postMessage;
                Worker.prototype.postMessage = function(message) { window.releaseWorker = () => {
                    window.releaseWorker = null;
                    post.call(this, message);
                }; };
            })();""")
            self.routed(page, snapshot)
            page.locator("#surface").click()
            page.wait_for_function("document.querySelector('#tps').textContent === '8.0'")
            line = page.locator("#trend")

            def curve():
                d = line.get_attribute("d")
                self.assertTrue(d.startswith("M2.00 "))
                self.assertIn(" 204.00 ", d)
                self.assertTrue(page.locator("#trend-fill").get_attribute("d").endswith(" L2 28 Z"))
                self.assertEqual(page.locator("#trend-tip").get_attribute("visibility"), "visible")
                return d

            seed = curve()
            snapshot["stream_window"] = dict(item="first", ended_at=100, seconds=2, text="hello " * 79 + "hello")
            page.wait_for_function("typeof window.releaseWorker === 'function'")
            self.assertEqual(curve(), seed)
            page.evaluate("releaseWorker()")
            page.wait_for_function("document.querySelector('#tps').textContent === '40.0'")
            live = curve()
            snapshot["stream_window"] = dict(item="second", ended_at=101, seconds=2, text="hello " * 119 + "hello")
            page.wait_for_function("typeof window.releaseWorker === 'function'")
            self.assertEqual(curve(), live)
            self.assertEqual(page.locator("#tps").text_content(), "40.0")
            self.assertIn("80 token", page.locator("#speed").get_attribute("title"))
            page.evaluate("releaseWorker()")
            page.wait_for_function("document.querySelector('#tps').textContent === '60.0'")
            self.assertNotEqual(curve(), live)
            snapshot["stream_window"] = None
            snapshot["active"].update(is_generating=False, activity_state="idle", tok_per_sec=54,
                                      tps_history=[8, 54], sample_ended_at=102)
            page.wait_for_function("document.querySelector('#tps').textContent === '54.0'")
            self.assertEqual(curve().count(" C"), 3)
            self.assertFalse(page.locator("#speed-label").is_visible())
            snapshot["active"].update(model_id="other", tps_history=[], sample_ended_at=None, tok_per_sec=None)
            page.wait_for_function("document.querySelector('#trend').getAttribute('d') === ''")
            self.assertEqual(page.locator("#spark-baseline").get_attribute("d"), "M2 22 H204")
            browser.close()

    def test_visible_edge_travels_in_both_sizes_at_the_reported_speed(self):
        active = {"thread_id": "t", "model_id": "m", "used_pct": 64, "activity_state": "streaming",
                  "is_generating": True, "current_sample": True, "tok_per_sec": 90, "speed_mode": "last_step"}
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            page = browser.new_page(viewport={"width": 352, "height": 188}, reduced_motion="no-preference",
                                    device_scale_factor=2)
            self.routed(page, {"active": active})
            rate_check = "r => Math.abs(window.__hudEdge.playbackRate - r) < 1e-5"
            for width, height, shape in [(54, 54, "circle"), (352, 188, "panel")]:
                if shape == "panel":
                    page.locator("#surface").click()
                page.wait_for_function("s => window.__hudEdge.shape === s", arg=shape)
                page.wait_for_function(rate_check, arg=1-1.2*math.expm1(-90/55))
                points = page.locator('#clip-path-d').evaluate('''p => {
                    const length = p.getTotalLength();
                    return Array.from({length:120}, (_,i) => {
                        const at = t => p.getPointAtLength(length*((t+1)%1));
                        const center = at(i/120), before = at(i/120-.001), after = at(i/120+.001);
                        const dx = after.x-before.x, dy = after.y-before.y, norm = Math.hypot(dx,dy);
                        return [center.x - 1.6*dy/norm, center.y + 1.6*dx/norm];
                    });
                }''')
                angles = [(math.atan2(y - height/2, x - width/2) / math.tau + .25) % 1 for x, y in points]
                points.extend([[width//2, height//2], [width//2, 15]])
                positions = []
                for phase in (.15, .44, .73):
                    page.evaluate("t => window.__hudEdge.setPhase(t, .25)", phase)
                    changes = page.locator('#edge-waves').evaluate('''(canvas, points) => {
                        const ctx = canvas.getContext('2d');
                        return points.map(([x,y]) => ctx.getImageData(Math.floor(2*x), Math.floor(2*y), 1, 1).data[3]);
                    }''', points)
                    if shape == "panel":
                        ambient = min(changes[:120])
                        self.assertGreater(ambient, 20)
                        boost = max(changes[:120]) - ambient
                        self.assertGreater(boost, 28)
                        crest = ambient + boost * .5
                    else:
                        crest = 12
                    lit = {i for i, alpha in enumerate(changes[:120]) if alpha > crest}
                    self.assertGreater(len(lit), 8)
                    self.assertLess(len(lit), 90 if shape == "panel" else 77)
                    primary = {i for i, angle in enumerate(angles) if abs((angle-phase+.5)%1-.5) < .12}
                    self.assertGreater(len(lit & primary), len(primary) * .6)
                    self.assertEqual(max(changes[120:]), 0)
                    positions.append(lit)
                self.assertGreater(len(positions[0] ^ positions[1]), 18)
                self.assertGreater(len(positions[1] ^ positions[2]), 18)
                page.evaluate("window.__hudEdge.setPhase()")
            active["tok_per_sec"] = 45
            page.wait_for_function(rate_check, arg=1-1.2*math.expm1(-45/55))
            active["current_sample"] = False
            page.wait_for_function(rate_check, arg=1)
            phase = page.evaluate("window.__hudEdge.orbitPhase")
            page.wait_for_function("t => window.__hudEdge.orbitPhase !== t", arg=phase)
            parked = page.evaluate('''() => {
                Object.defineProperty(document, 'hidden', {configurable:true, value:true});
                document.dispatchEvent(new Event('visibilitychange'));
                return [window.__hudEdge.orbitPhase, window.__hudEdge.breathPhase];
            }''')
            page.wait_for_timeout(150)
            self.assertEqual(page.evaluate("[window.__hudEdge.orbitPhase, window.__hudEdge.breathPhase]"), parked)
            page.evaluate("delete document.hidden; document.dispatchEvent(new Event('visibilitychange'))")
            page.wait_for_function("t => window.__hudEdge.orbitPhase !== t", arg=parked[0])
            browser.close()

    def test_streaming_edge_performance_orbit_and_breathing(self):
        active = {"used_pct": 64, "activity_state": "streaming", "is_generating": True}
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(channel="msedge")
            page = browser.new_page(viewport={"width": 352, "height": 188}, device_scale_factor=2,
                                    reduced_motion="reduce")
            self.routed(page, {"active": active})
            page.wait_for_function("window.__hudEdge.state === 'streaming'")
            page.locator("#surface").click()
            page.emulate_media(reduced_motion="no-preference")
            p95_ms = page.evaluate("""async () => {
                const nextFrame = () => new Promise(resolve => requestAnimationFrame(resolve));
                let previous = await nextFrame();
                const intervals = [];
                for (let i = 0; i < 130; i++) {
                    const now = await nextFrame();
                    if (i >= 10) intervals.push(now - previous);
                    previous = now;
                }
                intervals.sort((a, b) => a - b);
                return intervals[Math.ceil(.95 * intervals.length) - 1];
            }""")
            page.emulate_media(reduced_motion="reduce")
            results = page.evaluate("""async () => {
                const edge = window.__hudEdge;
                const ctx = document.querySelector('#edge-waves').getContext('2d');
                const path = document.querySelector('#clip-path-d');
                const length = path.getTotalLength();
                const count = 120;
                const points = Array.from({length: count}, (_, i) => {
                    const s = i / count;
                    const at = offset => path.getPointAtLength(length * ((s + offset + 1) % 1));
                    const p = at(0), a = at(-.001), b = at(.001);
                    const dx = b.x - a.x, dy = b.y - a.y, norm = Math.hypot(dx, dy);
                    return [p.x - 1.6 * dy / norm, p.y + 1.6 * dx / norm];
                });
                const alpha = (x,y) => ctx.getImageData(Math.floor(2*x), Math.floor(2*y), 1, 1).data[3];
                let drawMs = 0, max_ms = 0;
                for (let i = 0; i < 70; i++) {
                    await new Promise(resolve => requestAnimationFrame(resolve));
                    const start = performance.now();
                    edge.setPhase(i / 60, i / 90);
                    const elapsed = performance.now() - start;
                    if (i >= 10) {
                        drawMs += elapsed;
                        max_ms = Math.max(max_ms, elapsed);
                    }
                }
                const crests = [.15, .44, .73].map(phase => {
                    edge.setPhase(phase, .25);
                    const readings = points.map(([x,y]) => alpha(x,y));
                    const peak = Math.max(...readings);
                    return [peak / Math.max(1, Math.min(...readings)), readings.indexOf(peak)];
                });
                const presence = breath => {
                    edge.setPhase(.44, breath);
                    const rgba = ctx.getImageData(0, 0, ctx.canvas.width, ctx.canvas.height).data;
                    let sum = 0;
                    for (let i = 3; i < rgba.length; i += 4) sum += rgba[i];
                    return sum;
                };
                const breathing = presence(.25) / presence(.75);
                let center = 0, interior = 0;
                for (let orbit = 0; orbit < 36; orbit++) {
                    for (let breath = 0; breath < 4; breath++) {
                        edge.setPhase(orbit / 36, breath / 4);
                        center = Math.max(center, alpha(176,94));
                        interior = Math.max(interior, alpha(176,15));
                    }
                }
                return {mean_ms: drawMs / 60, max_ms, crests, breathing, center, interior};
            }""")
            browser.close()
        shifts = [min(abs(a[1] - b[1]), 120 - abs(a[1] - b[1]))
                  for a, b in zip(results["crests"], results["crests"][1:])]
        print(f"\nStreaming edge: mean_ms={results['mean_ms']:.4f}; max_ms={results['max_ms']:.4f}; "
              f"rAF p95_ms={p95_ms:.4f}; "
              f"crest ratios and positions={results['crests']}; shifts={shifts}; "
              f"inhale/exhale={results['breathing']:.4f}x; protected alpha="
              f"{results['center']}/{results['interior']} (144 frames)")
        self.assertLess(results["mean_ms"], 4)
        self.assertGreaterEqual(min(ratio for ratio, _ in results["crests"]), 2.2)
        self.assertGreater(min(shifts), 18)
        self.assertGreaterEqual(results["breathing"], 1.7)
        self.assertEqual((results["center"], results["interior"]), (0, 0))
