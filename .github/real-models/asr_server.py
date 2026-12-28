"""A small OpenAI-shaped speech-to-text server around faster-whisper, for
GitHub's real-models job only: POST /v1/audio/transcriptions with a file."""
import sys
from fastapi import FastAPI, File, Form, UploadFile
from faster_whisper import WhisperModel
import subprocess, tempfile, traceback, uvicorn
import numpy as np
from fastapi.responses import JSONResponse

model = WhisperModel(sys.argv[1] if len(sys.argv) > 1 else "tiny.en", device="cpu", compute_type="int8")
app = FastAPI()

@app.post("/v1/audio/transcriptions")
async def transcribe(file: UploadFile = File(...), model_name: str = Form("", alias="model"),
                     language: str = Form(""), prompt: str = Form(""), response_format: str = Form("json")):
    try:
        with tempfile.NamedTemporaryFile(suffix="-" + (file.filename or "note.ogg")) as f:
            f.write(await file.read())
            f.flush()
            # ffmpeg decodes the clip, so the audio library's version never matters.
            pcm = subprocess.run(["ffmpeg", "-loglevel", "error", "-i", f.name, "-f", "s16le", "-ac", "1", "-ar", "16000", "-"],
                                 check=True, capture_output=True).stdout
            audio = np.frombuffer(pcm, np.int16).astype(np.float32) / 32768.0
            segments, _ = model.transcribe(audio, language=language or None)
            segs = list(segments)
    except Exception as e:  # say what broke, for the job's log
        traceback.print_exc()
        return JSONResponse({"error": {"message": repr(e)}}, status_code=500)
    text = " ".join(s.text.strip() for s in segs)
    if response_format == "verbose_json":
        return {"text": text, "segments": [{"text": s.text, "avg_logprob": s.avg_logprob, "no_speech_prob": s.no_speech_prob} for s in segs]}
    return {"text": text}

uvicorn.run(app, host="127.0.0.1", port=8000, log_level="warning")
