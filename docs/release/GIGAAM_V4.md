# PTT2me 2.0.0: GigaAM v4 candidate

The fixed offline model is Sherpa's Russian–English GigaAM v4 RNN-T E2E
INT8-encoder bundle. The upstream archive and its SHA-256 are recorded in
[`vendor/README.md`](../../vendor/README.md). The separate v4 manifest pins
the bytes actually shipped with the Full build. The v3 manifest and the
published signed 1.4.0 record remain unchanged.

A v3-only installation needs Full for the first transition: the v3 updater
cannot verify v4 as its existing model. Full provisions the v4 model in a new
directory, without changing the v3 directory. A later model-free Update can
reuse a verified v4 model. No recognition engine or decoding profile changed.

The [automated release process](AUTOMATED_RELEASE.md) applies. No manual
run, checklist, or waiver is required.

## Local recognition comparison, 2026-11-30

Both runs used the same Apple Silicon Mac, two CPU threads, one warmup and
three measured repeats per clip on the same 16 Russian FLEURS files. These
are per-model runs of the production recognizer loader, not microphone,
paste, or end-to-end tests. The runner checked exact repeatability within each
run; it did not compare raw transcripts between runs.

| Model | WER | CER | Sum of per-clip median recognition times |
| --- | ---: | ---: | ---: |
| v3 (1.4.0) | 8/279 (2.867%) | 11/1724 (0.638%) | 12.46 s |
| v4 (2.0.0 candidate) | 8/279 (2.867%) | 15/1724 (0.870%) | 9.53 s |

The v4 total was 23.5% lower in this sequential run. This sample does not
establish an accuracy improvement, an end-to-end latency change, or results
on other Macs. Model load took 0.91 s versus 1.14 s; independent-process peak
RSS was 861 versus 1,009 MiB. No new measurements of English, code-switching,
punctuation, names, or numbers are claimed.
