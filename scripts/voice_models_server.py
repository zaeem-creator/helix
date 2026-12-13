#!/usr/bin/env python3
"""Local Helix Voice Models Service (loopback 127.0.0.1:7720).

Keeps three lightweight local neural models warm in memory:
1. Kokoro-82M ONNX TTS (natural streaming voice output)
2. Silero VAD v5 ONNX + openWakeWord (speech activity + wake-word detection)
3. Whisper Large v3 Turbo via MLX on Apple Silicon (or faster-whisper on CUDA/CPU)

Uses Python's stdlib ThreadingHTTPServer so no web framework dependencies are required.
"""

from __future__ import annotations

import argparse
import io
import json
import os
import threading
import time
import urllib.parse
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import numpy as np


REPO_ROOT = Path(__file__).resolve().parent.parent
MODELS_DIR = Path(os.environ.get("HELIX_MODELS_DIR", str(REPO_ROOT / "data" / "models")))


def decode_wav_to_16k_f32(wav_bytes: bytes) -> np.ndarray:
    with wave.open(io.BytesIO(wav_bytes), "rb") as wf:
        ch = wf.getnchannels()
        sw = wf.getsampwidth()
        sr = wf.getframerate()
        raw = wf.readframes(wf.getnframes())
    if sw == 2:
        arr = np.frombuffer(raw, dtype="<i2").astype(np.float32) / 32768.0
    elif sw == 4:
        arr = np.frombuffer(raw, dtype="<i4").astype(np.float32) / 2147483648.0
    else:
        raise ValueError(f"unsupported_wav_sample_width:{sw}")
    if ch > 1:
        arr = arr.reshape(-1, ch).mean(axis=1)
    if sr != 16000 and arr.size > 1:
        new_len = max(1, int(round(arr.size * 16000 / sr)))
        arr = np.interp(np.linspace(0, arr.size - 1, new_len), np.arange(arr.size), arr).astype(np.float32)
    return np.ascontiguousarray(arr, dtype=np.float32)


def encode_wav_pcm16(samples: np.ndarray, sample_rate: int) -> bytes:
    clipped = np.clip(samples.astype(np.float32), -1.0, 1.0)
    pcm16 = (clipped * 32767.0).astype("<i2")
    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sample_rate)
        wf.writeframes(pcm16.tobytes())
    return buf.getvalue()


class KokoroEngine:
    def __init__(self, model_dir: Path, default_voice: str = "bm_george", default_speed: float = 1.1) -> None:
        self.model_dir = model_dir
        self.default_voice = default_voice
        self.default_speed = default_speed
        self._lock = threading.Lock()
        self._kokoro: Any = None
        self.error: str | None = None

    def load(self) -> bool:
        with self._lock:
            if self._kokoro is not None:
                return True
            onnx_path = self.model_dir / "kokoro-v1.0.onnx"
            voices_path = self.model_dir / "voices-v1.0.bin"
            if not onnx_path.is_file() or not voices_path.is_file():
                self.error = f"missing Kokoro weights in {self.model_dir}"
                return False
            try:
                from kokoro_onnx import Kokoro  # type: ignore

                self._kokoro = Kokoro(str(onnx_path), str(voices_path))
                self.error = None
                return True
            except Exception as exc:
                self.error = str(exc)
                return False

    def synthesize(self, text: str, voice: str | None = None, speed: float | None = None) -> tuple[bytes, int, float]:
        if not self.load():
            raise RuntimeError(self.error or "kokoro_unavailable")
        v = (voice or self.default_voice).strip() or self.default_voice
        sp = float(speed if speed is not None else self.default_speed)
        lang = "en-gb" if v.startswith(("bm_", "bf_")) else "en-us"
        t0 = time.perf_counter()
        with self._lock:
            samples, sr = self._kokoro.create(text, voice=v, speed=sp, lang=lang)
        wav = encode_wav_pcm16(np.asarray(samples, dtype=np.float32), int(sr))
        return wav, int(sr), (time.perf_counter() - t0) * 1000.0


class SileroVadEngine:
    """Stateful Silero VAD v5 ONNX engine (16 kHz, 512-sample = 32 ms windows)."""

    WINDOW = 512
    CONTEXT = 64

    def __init__(self, model_path: Path) -> None:
        self.model_path = model_path
        self._lock = threading.Lock()
        self._sess: Any = None
        self._state = np.zeros((2, 1, 128), dtype=np.float32)
        self._context = np.zeros((1, self.CONTEXT), dtype=np.float32)
        self._sr = np.array(16000, dtype=np.int64)
        self._input_names: list[str] = []
        self.error: str | None = None

    def load(self) -> bool:
        with self._lock:
            if self._sess is not None:
                return True
            if not self.model_path.is_file():
                self.error = f"missing Silero VAD ONNX at {self.model_path}"
                return False
            try:
                import onnxruntime as ort  # type: ignore

                opts = ort.SessionOptions()
                opts.intra_op_num_threads = 1
                opts.inter_op_num_threads = 1
                self._sess = ort.InferenceSession(
                    str(self.model_path), sess_options=opts, providers=["CPUExecutionProvider"]
                )
                self._input_names = [i.name for i in self._sess.get_inputs()]
                self.error = None
                return True
            except Exception as exc:
                self.error = str(exc)
                return False

    def reset(self) -> None:
        with self._lock:
            self._state = np.zeros((2, 1, 128), dtype=np.float32)
            self._context = np.zeros((1, self.CONTEXT), dtype=np.float32)

    def score_pcm16(self, pcm_bytes: bytes, reset: bool = False) -> float:
        if not self.load():
            raise RuntimeError(self.error or "silero_vad_unavailable")
        if reset:
            self.reset()
        samples = np.frombuffer(pcm_bytes, dtype="<i2").astype(np.float32) / 32768.0
        if samples.size == 0:
            return 0.0
        max_prob = 0.0
        with self._lock:
            offset = 0
            while offset < samples.size:
                chunk = samples[offset : offset + self.WINDOW]
                offset += self.WINDOW
                if chunk.size < self.WINDOW:
                    chunk = np.pad(chunk, (0, self.WINDOW - chunk.size))
                x = chunk.reshape(1, self.WINDOW)
                if "state" in self._input_names:
                    # Silero VAD v5 (prepends 64-sample context window)
                    inp = np.concatenate([self._context, x], axis=1)
                    out, new_state = self._sess.run(
                        None, {"input": inp, "state": self._state, "sr": self._sr}
                    )
                    self._state = new_state
                    self._context = x[:, -self.CONTEXT :]
                    prob = float(out[0][0])
                else:
                    # Silero VAD v4 fallback (h, c)
                    h = self._state[0:1, :, :64]
                    c = self._state[1:2, :, :64]
                    out, hn, cn = self._sess.run(
                        None, {"input": x, "h": h, "c": c, "sr": self._sr}
                    )
                    self._state[0:1, :, :64] = hn
                    self._state[1:2, :, :64] = cn
                    prob = float(out[0][0])
                if prob > max_prob:
                    max_prob = prob
        return max_prob


class WakeWordEngine:
    """openWakeWord detector (prefers custom data/models/wake/*.onnx if present)."""

    def __init__(self, wake_dir: Path) -> None:
        self.wake_dir = wake_dir
        self._lock = threading.Lock()
        self._model: Any = None
        self.active_models: list[str] = []
        self.error: str | None = None

    def load(self) -> bool:
        with self._lock:
            if self._model is not None:
                return True
            try:
                from openwakeword.model import Model as OwwModel  # type: ignore

                custom = sorted(self.wake_dir.glob("*.onnx")) if self.wake_dir.is_dir() else []
                if custom:
                    paths = [str(p) for p in custom]
                    self._model = OwwModel(wakeword_models=paths, inference_framework="onnx")
                else:
                    # Falls back to installed openWakeWord models (e.g. hey_jarvis / alexa)
                    self._model = OwwModel(inference_framework="onnx")
                self.active_models = list(self._model.models.keys())
                self.error = None
                return True
            except Exception as exc:
                self.error = str(exc)
                return False

    def score_pcm16(self, pcm_bytes: bytes, reset: bool = False) -> tuple[float, str]:
        if not self.load():
            raise RuntimeError(self.error or "wake_word_unavailable")
        samples = np.frombuffer(pcm_bytes, dtype="<i2")
        if samples.size == 0:
            return 0.0, ""
        with self._lock:
            if reset:
                self._model.reset()
            preds = self._model.predict(samples)
        if not preds:
            return 0.0, ""
        best_name, best_score = max(preds.items(), key=lambda kv: float(kv[1]))
        return float(best_score), str(best_name)


class SttEngine:
    """Local Whisper Large v3 Turbo (MLX Metal GPU on Apple Silicon, faster-whisper elsewhere)."""

    def __init__(self, mlx_model: str = "mlx-community/whisper-large-v3-turbo") -> None:
        self.mlx_model = mlx_model
        self._lock = threading.Lock()
        self.backend: str | None = None
        self._fw_model: Any = None
        self.error: str | None = None

    def load(self) -> bool:
        with self._lock:
            if self.backend is not None:
                return True
            # Prefer Apple Silicon MLX GPU
            try:
                import mlx_whisper  # type: ignore  # noqa: F401

                self.backend = "mlx"
                self.error = None
                return True
            except Exception:
                pass
            # Fallback to faster-whisper (CUDA/CPU)
            try:
                from faster_whisper import WhisperModel  # type: ignore

                fw_id = os.environ.get("HELIX_FW_MODEL", "Systran/faster-distil-whisper-large-v3")
                self._fw_model = WhisperModel(fw_id, device="auto", compute_type="int8")
                self.backend = "faster-whisper"
                self.error = None
                return True
            except Exception as exc:
                self.error = str(exc)
                return False

    def transcribe_wav(self, wav_bytes: bytes) -> tuple[str, float]:
        if not self.load():
            raise RuntimeError(self.error or "stt_unavailable")
        t0 = time.perf_counter()
        audio_16k = decode_wav_to_16k_f32(wav_bytes)
        with self._lock:
            if self.backend == "mlx":
                import mlx_whisper  # type: ignore

                res = mlx_whisper.transcribe(
                    audio_16k,
                    path_or_hf_repo=self.mlx_model,
                    language="en",
                    condition_on_previous_text=False,
                )
                text = str(res.get("text", "")).strip()
            else:
                segs, _ = self._fw_model.transcribe(audio_16k, language="en", vad_filter=False)
                text = " ".join(s.text.strip() for s in segs).strip()
        return text, (time.perf_counter() - t0) * 1000.0


class VoiceServiceState:
    def __init__(self, models_dir: Path, tts_voice: str, tts_speed: float, stt_model: str) -> None:
        self.kokoro = KokoroEngine(models_dir / "kokoro", tts_voice, tts_speed)
        self.vad = SileroVadEngine(models_dir / "vad" / "silero_vad.onnx")
        self.wake = WakeWordEngine(models_dir / "wake")
        self.stt = SttEngine(stt_model)

    def preload(self) -> None:
        self.kokoro.load()
        self.vad.load()
        self.wake.load()
        self.stt.load()
        # Warm MLX Whisper graph with 0.3s of silence so first real utterance is fast.
        if self.stt.backend == "mlx":
            try:
                silent_wav = encode_wav_pcm16(np.zeros(4800, dtype=np.float32), 16000)
                self.stt.transcribe_wav(silent_wav)
            except Exception:
                pass


def make_handler(state: VoiceServiceState) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, fmt: str, *args: Any) -> None:
            # Keep stdout quiet except startup/errors.
            return

        def _send_json(self, code: int, payload: dict[str, Any]) -> None:
            raw = json.dumps(payload).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def _read_body(self) -> bytes:
            length = int(self.headers.get("Content-Length", "0") or "0")
            return self.rfile.read(length) if length > 0 else b""

        def do_GET(self) -> None:  # noqa: N802
            parsed = urllib.parse.urlparse(self.path)
            if parsed.path in ("/health", "/healthz"):
                self._send_json(
                    200,
                    {
                        "ok": True,
                        "kokoro": {
                            "ready": state.kokoro._kokoro is not None,
                            "voice": state.kokoro.default_voice,
                            "error": state.kokoro.error,
                        },
                        "silero_vad": {
                            "ready": state.vad._sess is not None,
                            "error": state.vad.error,
                        },
                        "wake_word": {
                            "ready": state.wake._model is not None,
                            "models": state.wake.active_models,
                            "error": state.wake.error,
                        },
                        "stt": {
                            "ready": state.stt.backend is not None,
                            "backend": state.stt.backend,
                            "model": state.stt.mlx_model,
                            "error": state.stt.error,
                        },
                    },
                )
                return
            self._send_json(404, {"error": "not_found"})

        def do_POST(self) -> None:  # noqa: N802
            parsed = urllib.parse.urlparse(self.path)
            qs = urllib.parse.parse_qs(parsed.query)
            body = self._read_body()
            try:
                if parsed.path == "/tts":
                    req = json.loads(body.decode("utf-8") or "{}")
                    text = str(req.get("text", "")).strip()
                    if not text:
                        self._send_json(400, {"error": "text_required"})
                        return
                    wav, sr, ms = state.kokoro.synthesize(
                        text,
                        voice=req.get("voice"),
                        speed=req.get("speed"),
                    )
                    self.send_response(200)
                    self.send_header("Content-Type", "audio/wav")
                    self.send_header("X-Sample-Rate", str(sr))
                    self.send_header("X-Latency-Ms", f"{ms:.1f}")
                    self.send_header("Content-Length", str(len(wav)))
                    self.end_headers()
                    self.wfile.write(wav)
                    return

                if parsed.path == "/stt":
                    if not body:
                        self._send_json(400, {"error": "wav_body_required"})
                        return
                    text, ms = state.stt.transcribe_wav(body)
                    self._send_json(
                        200,
                        {
                            "ok": True,
                            "text": text,
                            "backend": state.stt.backend,
                            "model": state.stt.mlx_model,
                            "latency_ms": round(ms, 1),
                        },
                    )
                    return

                if parsed.path == "/vad":
                    reset = qs.get("reset", ["0"])[0] == "1"
                    thresh = float(qs.get("threshold", ["0.5"])[0])
                    prob = state.vad.score_pcm16(body, reset=reset)
                    self._send_json(200, {"prob": round(prob, 4), "is_speech": prob >= thresh})
                    return

                if parsed.path == "/wake":
                    reset = qs.get("reset", ["0"])[0] == "1"
                    thresh = float(qs.get("threshold", ["0.65"])[0])
                    score, model_name = state.wake.score_pcm16(body, reset=reset)
                    self._send_json(
                        200,
                        {
                            "score": round(score, 4),
                            "triggered": score >= thresh,
                            "model": model_name,
                        },
                    )
                    return

                self._send_json(404, {"error": "not_found"})
            except Exception as exc:
                self._send_json(503, {"ok": False, "error": str(exc)})

    return Handler


def main() -> None:
    ap = argparse.ArgumentParser(description="Helix local voice models server")
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=7720)
    ap.add_argument("--models-dir", default=str(MODELS_DIR))
    ap.add_argument("--voice", default=os.environ.get("HELIX_TTS_VOICE", "bm_george"))
    ap.add_argument("--speed", type=float, default=float(os.environ.get("HELIX_TTS_SPEED", "1.1")))
    ap.add_argument(
        "--stt-model",
        default=os.environ.get("HELIX_STT_MODEL", "mlx-community/whisper-large-v3-turbo"),
    )
    ap.add_argument("--preload", action="store_true", help="Load all models before serving")
    args = ap.parse_args()

    state = VoiceServiceState(Path(args.models_dir), args.voice, args.speed, args.stt_model)
    if args.preload:
        print("Preloading Kokoro-82M, Silero VAD, openWakeWord, and Whisper Large v3 Turbo...", flush=True)
        state.preload()

    server = ThreadingHTTPServer((args.host, args.port), make_handler(state))
    print(f"Helix voice-models server listening on http://{args.host}:{args.port}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
