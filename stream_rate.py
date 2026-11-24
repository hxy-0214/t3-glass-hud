"""Throughput of provider-reported output over timestamped response or turn intervals."""
from dataclasses import dataclass


class LiveTextWindow:
    """Keep the appended text between two updates of one streaming T3 item."""

    max_gap = 8.0

    def __init__(self):
        self.clear()

    def clear(self):
        self.key = None
        self.text = ""
        self.stamp = 0.0
        self.window = None

    def observe(self, key, text, stamp, now, started=None):
        if stamp is None or not 0 <= now - stamp <= self.max_gap:
            self.clear()
            return None
        if key == self.key and text == self.text:
            return self.window if now - self.stamp <= self.max_gap else None
        if key != self.key and text and started is not None and .25 <= stamp - started <= self.max_gap:
            self.key, self.text, self.stamp = key, "", started
        seconds = stamp - self.stamp
        if key == self.key and text.startswith(self.text) and 0 < seconds <= self.max_gap:
            if seconds < .25:
                return self.window
            self.window = {"item": key[-1], "ended_at": stamp, "seconds": seconds,
                           "text": text[len(self.text):]}
        else:
            self.window = None
        self.key, self.text, self.stamp = key, text, stamp
        return self.window


@dataclass(frozen=True)
class RateSample:
    model: str | None
    tokens: int
    seconds: float
    ended_at: float

    @property
    def rate(self):
        return round(self.tokens / self.seconds, 1)


def rate_stats(samples, model):
    scoped = [sample for sample in samples if sample.model == model]
    last = scoped[-1] if scoped else None
    seconds = sum(sample.seconds for sample in scoped)
    return {
        "tok_per_sec": last.rate if last else None,
        "sample_ended_at": last.ended_at if last else None,
        "last_step_tokens": last.tokens if last else None,
        "last_step_duration_sec": last.seconds if last else None,
        "avg_tok_per_sec": round(sum(sample.tokens for sample in scoped) / seconds, 1) if seconds else None,
        "peak_tok_per_sec": max((sample.rate for sample in scoped), default=None),
        "tps_history": [sample.rate for sample in scoped[-16:]],
    }
