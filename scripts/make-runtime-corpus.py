#!/usr/bin/env python3
"""Generate the fixed offline Russian formant-speech workload for Runtime comparisons.

This fixture tests repeatability and latency. It cannot estimate real-world WER.
No downloads, microphone, speech service or third-party libraries are needed.
"""
import argparse
import hashlib
import json
from math import cos, exp, pi, sin
from pathlib import Path
import random
import struct
import wave

RATE = 16_000
# Text, duration scale, base pitch in Hz.
CASES = (
    ("мама мыла раму", 1.08, 128),
    ("папа купил лампу", 1.09, 117),
    ("мама и папа дома", 1.01, 146),
    ("у мамы была лампа", 1.13, 133),
)
# Center frequencies (Hz), gain, turbulent noise, voicing.
PHONEMES = {
    "_": (500, 1400, 2500, 3450, 0, 0, 0),
    "a": (770, 1230, 2580, 3500, 1, 0.008, 1),
    "@": (540, 1390, 2440, 3420, 0.71, 0.006, 1),
    "o": (490, 835, 2510, 3360, 0.92, 0.008, 1),
    "u": (345, 750, 2250, 3300, 0.86, 0.005, 1),
    "i": (280, 2250, 3030, 3760, 0.84, 0.006, 1),
    "y": (380, 1610, 2320, 3250, 0.88, 0.005, 1),
    "m": (255, 1050, 2250, 3320, 0.48, 0.001, 1),
    "l": (340, 930, 2650, 3550, 0.60, 0.005, 1),
    "r": (385, 1480, 2190, 3400, 0.64, 0.03, 1),
    "b": (235, 955, 2170, 3180, 0.26, 0.002, 1),
    "d": (225, 1730, 2720, 3700, 0.25, 0.002, 1),
    "p": (300, 960, 2220, 3400, 0, 0, 0),
    "k": (270, 1540, 1900, 3440, 0, 0, 0),
    "P": (520, 1230, 2320, 3300, 0.45, 0.60, 0),
    "K": (540, 1550, 2090, 3570, 0.58, 0.75, 0),
    "D": (430, 1590, 3010, 4110, 0.36, 0.55, 0.44),
    "B": (380, 1080, 2230, 3350, 0.36, 0.39, 0.47),
}
LEXICON = {
    "мама": "m105 a190 m99 @140",
    "мамы": "m105 a177 m104 y158",
    "мыла": "m98 y194 l85 @128",
    "раму": "r85 a180 m97 u183",
    "папа": "p85 P21 a190 p104 P20 @161",
    "купил": "k83 K38 u123 p87 P27 i201 l124",
    "лампу": "l99 a181 m95 p89 P26 u156",
    "лампа": "l101 a177 m93 p88 P21 @158",
    "дома": "d80 D23 o195 m100 @158",
    "была": "b84 B23 y114 l87 a190",
    "у": "u172",
    "и": "i162",
}


def render(index, sentence, scale, pitch):
    rng = random.Random(20261219 + index)
    segments = ["_152"]
    for position, word in enumerate(sentence.split()):
        if position:
            segments.append("_40" if word in ("и", "у") else "_65")
        segments.extend(LEXICON[word].split())
    segments.append("_250")
    phones = [(s[0], round(RATE * int(s[1:]) * scale / 1000)) for s in segments]
    count = sum(length for _, length in phones)
    audio = []
    phase = previous = 0
    # Four damped resonators, interpolated at the boundaries of adjacent phones.
    state = [(0.0, 0.0)] * 4
    radii = [exp(-pi * width / RATE) for width in (84, 100, 155, 230)]
    for i, (symbol, length) in enumerate(phones):
        target = PHONEMES[symbol]
        before = PHONEMES[phones[max(0, i - 1)][0]]
        after = PHONEMES[phones[min(len(phones) - 1, i + 1)][0]]
        transition = min(length * 0.5, RATE * 0.038)
        stress = float(symbol in "aoyiu" and length > RATE * 0.165)
        for j in range(length):
            t = len(audio) / RATE
            fraction = len(audio) / count
            x = 0.25 * (1 - cos(pi * max(0, 1 - j / transition)))
            y = 0.25 * (1 - cos(pi * max(0, 1 - (length - 1 - j) / transition)))
            *frequencies, gain, noise, voice = [
                (1 - x - y) * cur + x * left + y * right
                for cur, left, right in zip(target, before, after)
            ]
            if symbol == "r":
                gain *= 0.58 + 0.42 * cos(2 * pi * 24 * t)
            f0 = pitch * (1.06 - 0.21 * fraction + 0.061 * sin(2 * pi * 1.55 * t)
                          + 0.016 * sin(2 * pi * 5.1 * t) + 0.058 * stress)
            phase = (phase + f0 / RATE) % 1.0
            if phase < 0.40:
                source = 0.5 - 0.5 * cos(pi * phase / 0.40)
            elif phase < 0.56:
                source = cos(pi * 0.5 * (phase - 0.4) / 0.16)
            else:
                source = 0
            excitation = voice * (source - previous) * 12 + rng.uniform(-1, 1) * noise
            previous = source
            result = 0.0
            for n, frequency in enumerate(frequencies):
                r = radii[n]
                omega = 2 * pi * frequency / RATE
                last, older = state[n]
                value = ((1 - r) * sin(omega) * excitation
                         + 2 * r * cos(omega) * last - r * r * older)
                state[n] = value, last
                result += value * (1, 0.69, 0.43, 0.22)[n]
            audio.append(result * gain * (0.94 + 0.06 * cos(2 * pi * 1.6 * t)))
    peak = max(map(abs, audio))
    samples = [round(v * 27400 / peak) for v in audio]
    return struct.pack(f"<{len(samples)}h", *samples)


def generate(output):
    if output.is_symlink() or any((p / ".git").exists() for p in output.resolve().parents):
        raise ValueError("use a new directory outside the repository")
    output.mkdir(mode=0o700)
    rows = []
    for index, (sentence, scale, pitch) in enumerate(CASES):
        identifier = f"synthetic-ru-{index + 1:02d}"
        path = output / f"{identifier}.wav"
        pcm = render(index, sentence, scale, pitch)
        with wave.open(str(path), "wb") as wav:
            wav.setparams((1, 2, RATE, 0, "NONE", "not compressed"))
            wav.writeframes(pcm)
        frames = len(pcm) // 2
        rows.append({
            "id": identifier, "wav": path.name, "reference": sentence,
            "duration_seconds": frames / RATE,
            "source": "Offline synthetic Russian formant speech, fixed seed, v1",
            "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "frames": frames, "format": "mono 16000 Hz PCM16 WAV",
        })
    manifest = json.dumps(rows, ensure_ascii=False, indent=2) + "\n"
    (output / "manifest.json").write_text(manifest, encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="new directory outside Git")
    try:
        generate(parser.parse_args().output)
    except (OSError, ValueError) as error:
        parser.error(error.strerror if isinstance(error, OSError) else str(error))
