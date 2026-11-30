# Local GigaAM v4 build assets

Before running `scripts/build-app.sh`, place these exact files in
`vendor/models/gigaam-v4-rnnt/`:

```text
encoder.int8.onnx
decoder.onnx
joiner.onnx
tokens.txt
```

They come from the upstream converted bundle:

```text
sherpa-onnx-nemo-transducer-punct-giga-am-v4-ru-en-2026-11-28
```

The [Sherpa release asset](https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-transducer-punct-giga-am-v4-ru-en-2026-11-28.tar.bz2)
should have SHA-256 `e4221f872c942dd8b552df3c855eb7a7a01ab11893a0aceae7578bef2b5b2b23`.
The build also verifies each file against the pinned manifest.

The model files are local, ignored build inputs and are not stored in this
repository. PTT2me intentionally does not support runtime downloading or a
network fallback.
