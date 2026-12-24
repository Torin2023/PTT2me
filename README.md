# PTT2me

**[Скачать актуальную Preview-версию и прочитать инструкцию по установке](https://torin2023.github.io/PTT2me/#install)** · [Все выпуски на GitHub](https://github.com/Torin2023/PTT2me/releases)

**Текущий Pre-release на GitHub: [PTT2me 3.1.2 Preview](https://github.com/Torin2023/PTT2me/releases/tag/v3.1.2).**

PTT2me is a minimal, fully local macOS menu-bar app: hold Fn/Globe, speak,
release the key, and the recognized text is inserted at the cursor's
current location. PTT2me releases 2.x and 3.x use the offline Russian–English GigaAM v4
RNN-T model. A Full build contains that model for an offline first launch, then keeps the verified copy
outside the application bundle so later model-free Update builds can reuse it.
Insertion uses Accessibility to validate the focused field and reject secure
input, then sends ordinary text through the macOS pasteboard and Command-V.
The previous pasteboard is restored unless newer contents appeared meanwhile.

## Requirements and workflow

- Apple Silicon (`arm64`) Mac
- macOS 15 Sequoia or newer for PTT2me 3.1.2 Preview

For a first installation, use the Full package from the website. The signed
update channel also offers Full when an existing installation has only the v3
model.

Preview 1.4.0 introduced measured Russian WER/CER, an optional faster recognition
profile, additional native clipboard checks, clearer diagnostics and recovery
updates. See the [historical 1.4.0 release plan and coverage limits](docs/release/NEXT_PREVIEW.md)
and [benchmark methodology](docs/performance.md). The app remains ad-hoc signed,
without Apple Developer ID or notarization. The trusted Ed25519 update key and
all update verification remain required.

## Cloud development without Codespaces

Repository work can be delegated to Codex Cloud from a browser or mobile
device without a running local computer. Connect `Torin2023/PTT2me` in
[Codex Cloud](https://chatgpt.com/codex), create an environment for the
repository, and set its setup command to:

```bash
bash scripts/cloud-setup.sh
```

The setup uses the exact Rust version in `rust-toolchain.toml`, installs the
repository's formatting, lint, audit, and cross-target tools, and fetches only
dependencies locked by `Cargo.lock`. It also refreshes the RustSec advisory
database and audits `Cargo.lock` while setup internet is available; later
checks use that snapshot with `cargo audit --no-fetch --deny warnings`. The
environment needs no repository or application secrets. Agent internet access
can remain disabled after setup.

On Apple Silicon the setup also prepares the
checksum-pinned Sherpa/ONNX native libraries under `target/native/`. If you
clear `target/`, run `bash scripts/prepare-sherpa-runtime.sh` before the
next Cargo build or test. A plain Cargo build does not fetch an unverified
native archive.

PTT2me intentionally does not use GitHub Codespaces. Codex Cloud is a Linux
editing environment, while PTT2me is a macOS-only application. The development
workflow therefore separates responsibilities:

| Environment | Supported work |
| --- | --- |
| Codex Cloud | Inspect and edit files, format, cross-target check, audit, create a branch and Pull Request |
| GitHub Actions on macOS | Compile, run all unit and integration tests, run Clippy, audit dependencies |
| Controlled Apple Silicon Mac | Launch PTT2me, verify TCC and PTT behavior, build and validate release DMGs |

Every task follows one Issue or prompt → one `codex/<task>` branch → one Pull
Request. Direct changes to `main` are prohibited. A Pull Request is merged only
after the required `Format, test, lint, and audit` check succeeds. Repository
rules and agent-specific constraints are documented in `AGENTS.md`.

PTT2me verifies and prepares its fixed model at startup. When the status
becomes `Готово`, hold Fn/Globe while speaking and release it. Fn/Globe and a
500 ms hold threshold are the default settings. Recording begins immediately
when the trigger is pressed; a hold that reaches the selected threshold is
recognized on release. The app keeps recording for another 180 ms, recognizes
the captured phrase, and inserts a
non-empty result into whichever editable field owns the cursor at that moment.
A capture ends automatically after 25 seconds.

Loading the recognition engine has a 180-second deadline; each transcription
has a 60-second deadline. Recognition runs in one supervised child process. If
a deadline expires, PTT2me rejects late results, blocks new dictation, and
kills and reaps that child before a replacement can start. It attempts one
bounded automatic reload; if recovery fails, the menu offers
`Повторить запуск распознавания` after cleanup ownership is resolved. Quitting
uses the same cleanup path. If cleanup exceeds three seconds, the app stays
responsive and retains ownership until the child is actually reaped instead
of abandoning it.

Completed microphone captures are converted to mono 16 kHz for GigaAM. When
the device rate differs, a windowed-sinc filter prevents high-frequency noise
from folding into the speech band during conversion. Native 16 kHz audio is
passed through unchanged. See [audio quality checks](docs/audio-quality.md)
for automated signal tests and the reproducible recognition comparison;
signal fidelity alone does not establish a reduction in word errors. Manual
testing is not a release requirement.

Insertion uses Accessibility to inspect the focused field and rejects secure
text fields. For ordinary text, PTT2me temporarily uses the full macOS
pasteboard and Command-V so browser and web-based editors receive a normal
paste event. PTT2me can restore the previous clipboard early if it can
verify the exact text change in the same focused field. If verification is
unavailable, the **Восстановление буфера** menu sets the fallback delay after
Command-V: 250, 500, 750 (default), or 1000 ms. The choice is saved. A newer
pasteboard change is never overwritten.

Immediately before Command-V, PTT2me also checks that the temporary pasteboard
still belongs to the current insertion. A copy made during the settle delay
cancels insertion and keeps the newer clipboard contents.

A short press is preserved: PTT2me replays it once to macOS, so the normal
Fn/Globe input-source action still works. The same applies to a short press of
any assigned ordinary key. If the assigned key is used in a combination, the
combination is passed through in its original order instead of starting
dictation.

The menu contains the trigger controls:

```text
● Готово
PTT2me <version>
  Сайт PTT2me
  Справка…
  Проверить обновления
Открыть настройки…   (only while a required permission is missing)
Клавиша активации
  <selected key>
  Назначить…
  Сбросить на Fn / Globe
Порог удержания
  250 мс
  500 мс
  750 мс
Пробел в конце фразы
Форматирование чисел и дат
Восстановление буфера
  250 / 500 / 750 / 1000 мс
Распознавание
  <active profile>
  Сбалансированный
  Быстрый (выше нагрузка)
  Выбор применяется после перезапуска PTT2me
────────────
Выйти
```

The updater action changes when a signed release is available or downloaded.

The first row always shows dictation status. When applicable, it also shows
update progress, an update error, or `Версия устарела`. Ordinary use with a
current installation leaves the right-hand part empty.
The version row opens the project website, manual update check, and a built-in
Russian help window that works offline. While a permission is missing,
`Открыть настройки…` opens its exact Privacy & Security pane and can be used
repeatedly.

Choose `Клавиша активации` → `Назначить…`, then press the key to use for
dictation. Press Escape to cancel assignment. `Сбросить на Fn / Globe` restores
the default trigger. Escape, Caps Lock, media keys, Power, and Touch ID are
not accepted as assigned triggers and leave the current trigger unchanged.

Choose one of the exact `Порог удержания` values: 250, 500, or 750 ms. A hold
shorter than the selected value is replayed normally; a longer hold records
and is consumed so it does not type or invoke its usual system action.

`Пробел в конце фразы` is disabled by default. When enabled, PTT2me appends one
ASCII space to each non-empty recognized phrase after trimming outer
whitespace. The option persists across application restarts. Recognition
punctuation is unchanged by this setting.

`Форматирование чисел и дат` is disabled by default and persists across restarts.
Enable it to format numbers, identifiers and complete dates without a voice command.
For example, `Номер ноль четыре сорок два тринадцать дробь пять` → `Номер 044213/5`,
`23 декабря 2026 года` → `23.12.2026`. Explicit lists remain separate; ambiguous number groups retain their boundaries.
When disabled, the original recognized text is inserted. The model and latency profile are unchanged; text formatting stays offline.

`Распознавание` selects the balanced (2 threads, default) or fast (4 threads)
profile. The selection persists and takes effect after restarting PTT2me;
worker recovery retains the active session profile. Fast mode trades higher
CPU use for lower measured recognizer latency on the tested Mac; see
[measurements and limitations](docs/performance.md).

`Выйти` terminates the app.

## Downloads and release information

Use the [official installation guide](https://torin2023.github.io/PTT2me/#install)
to download Full. The [GitHub Releases list](https://github.com/Torin2023/PTT2me/releases)
contains release notes, checksums, and signed update manifests for each version.
The Update package does not contain a model and is intended for existing
installations with the required model already verified.

Preview builds are ad-hoc signed, without Apple Developer ID or notarization.
See each release's notes for its automated checks and coverage limits.

## Build

Place these four non-empty build assets in
`vendor/models/gigaam-v4-rnnt/`:

```text
encoder.int8.onnx
decoder.onnx
joiner.onnx
tokens.txt
```

Then run:

```bash
scripts/build-app.sh \
  --variant full \
  --model-manifest models/manifests/gigaam-v4-rnnt-v1.json \
  --model-source vendor/models/gigaam-v4-rnnt
```

The script builds only `aarch64-apple-darwin`, obtains the two native runtime
libraries from the Cargo release output, verifies the exact committed model
manifest, and creates the self-contained Full app at `dist/PTT2me.app`.
The release coordinator creates the Update variant from the same compiled app
and removes only `Contents/Resources/models`.

## Automated checks

Every pull request and push to `main` reports the required
`Format, test, lint, and audit` check. CI selects work from the changed inputs:
documentation/release metadata uses lightweight policy checks; site changes
run site checks; application, dependency, toolchain, model, key, test or workflow
changes require the full Apple Silicon macOS gate. Unknown paths select the
full gate. The complete commands remain available:

```bash
bash scripts/test-shell-contracts.sh
cargo fmt --all -- --check
cargo test --all-targets --features test-support -- --test-threads=1
cargo clippy --all-targets --features test-support -- -D warnings
cargo audit --no-fetch --deny warnings
```

CI may reuse a successful full run for identical tracked application inputs,
workflow/policy, macOS image and RustSec revision for at most 24 hours. It verifies
the producer run, executed steps and evidence artifact; a cache hit alone is
never sufficient. Missing or invalid evidence runs the full gate. A manual
`workflow_dispatch` always forces all checks. See
[`docs/release/AUTOMATED_RELEASE.md`](docs/release/AUTOMATED_RELEASE.md) for the
selection table, provenance checks and limitations. `cloud-setup.sh` performs
the fresh strict audit once; CI does not immediately repeat the same audit.

Site PRs run build/tests, lint and export. On `main`, Pages owns those steps
when its path filter matches; otherwise CI runs any selected site checks.
Pages always retains the independent verification of the published signed
record and DMGs. No application test result substitutes for delivery verification.

These checks compile and test the program; they do not download or substitute
an ASR model. Release builds consume the fixed GigaAM v4 RNN-T files supplied
locally at the release gate. Full contains them for bootstrap; Update does not.

## Release artifacts

The controlled release command `scripts/build-release-artifacts.sh` creates
both DMGs and their checksums from one clean Git commit:

```text
PTT2me-X.Y.Z-full-macos-arm64.dmg
PTT2me-X.Y.Z-update-macos-arm64.dmg
PTT2me-X.Y.Z-signed-update-manifest.json
```

Full and Update contain the same executable, frameworks, version, build,
source commit, and update-verification public key. Full also contains the fixed
model; Update contains no model. The product site and every fresh installation
use Full only. Update is selected only inside an already installed PTT2me.

The release coordinator requires an explicit stable version, 12-digit UTC
build, exact clean `HEAD`, model source, committed model manifest, publication
timestamp, and matching key pair. The private signing key must remain outside
Git.

### Reproducible release gates

On a controlled Apple Silicon Mac, run the production builder. It always calls
the fail-closed `scripts/release-preflight.sh` internally; do not run the same
preflight separately as another required step. Its standalone command remains
available for diagnosing inputs before a build. The model directory and private
key are external release inputs; the scripts never download, generate, or
replace them:

```bash
scripts/build-release-artifacts.sh \
  --version X.Y.Z \
  --build YYYYMMDDHHMM \
  --source-commit COMMIT \
  --model-manifest models/manifests/gigaam-v4-rnnt-v1.json \
  --model-source /absolute/path/to/gigaam-v4-rnnt \
  --public-key updates/public-key.txt \
  --private-key /absolute/path/outside/git/private-key.txt \
  --published-at YYYY-MM-DDTHH:MM:SSZ \
  --output-dir /absolute/path/to/empty-release-set
```

The builder writes exactly five no-overwrite outputs into the selected
directory. Create the local tag for the exact binary source (do not move an
existing tag), then verify that closed set once with the expected tag, without
the private key or builder workspace:

```bash
git tag vX.Y.Z COMMIT

scripts/verify-release-artifacts.sh \
  --version X.Y.Z \
  --source-commit COMMIT \
  --full-dmg /absolute/path/to/release-set/PTT2me-X.Y.Z-full-macos-arm64.dmg \
  --full-checksum /absolute/path/to/release-set/PTT2me-X.Y.Z-full-macos-arm64.dmg.sha256 \
  --update-dmg /absolute/path/to/release-set/PTT2me-X.Y.Z-update-macos-arm64.dmg \
  --update-checksum /absolute/path/to/release-set/PTT2me-X.Y.Z-update-macos-arm64.dmg.sha256 \
  --manifest /absolute/path/to/release-set/PTT2me-X.Y.Z-signed-update-manifest.json \
  --public-key updates/public-key.txt \
  --model-manifest models/manifests/gigaam-v4-rnnt-v1.json \
  --expected-tag vX.Y.Z
```

The tag must resolve to the signed source commit. Retain the verifier result
with the exact identity and hashes outside Git. Repeat it if artifacts,
source/tag, key, model manifest, verifier or relevant environment change, or the
previous result is incomplete. Documentation edits alone do not require another
build or full verifier run. Public download/hash and Pages signature/tag/model
checks still run at publication to verify the delivered bytes.

The preflight, builder, and verifier do not publish GitHub Release or the Pages stable channel.
Publication is a separate owner-authorized workflow after the applicable CI,
preflight/build and independent artifact verification pass. Manual testing is
not a release or publication requirement; no manual P0 checklist or waiver is
required. Follow the current
[automated release process and coverage limits](docs/release/AUTOMATED_RELEASE.md).
The [Preview 1.3.2 exception](docs/release/1.3.2-preview-exception.md) remains a
historical record, not a requirement for future releases.

The controlled [AppKit/WebKit insertion fixture](docs/testing/INSERTION_GUI.md)
checks final field contents, focus changes, password rejection, and clipboard
preservation through the production insertion modules. CI builds the fixture;
execution requires a macOS GUI session with Accessibility and event-posting
access. For 2.0.4, all 12 scenarios must pass in that session before building
the DMGs. The [release requirements for 2.0.4](docs/release/AUTOMATED_RELEASE.md#дополнительные-условия-выпуска-204)
also cover dictation through `Runtime`, updater checks and installation of
the verified candidate. Building the fixture alone does not test insertion.

## Updating

Preview 1.0.5 cannot discover newer builds. Versions 1.1.0 and 1.1.1 can check
the signed stable channel, but their updater cannot download the build that
contains its fix. Use the [official installation guide](https://torin2023.github.io/PTT2me/#install)
for the current Full DMG for Apple Silicon and macOS 15 or later. Replace the old app in Applications once.
Starting with 1.1.2, PTT2me can download subsequent signed updates through the
flow described below.

- The first automatic manifest request starts no earlier than 60 seconds after
  launch. Later automatic requests run no more than once per 24 hours.
  `Проверить обновления` in the version submenu bypasses the interval and
  opens an update window. Automatic checks never open that window.
- The signed release record is requested from GitHub Pages without a user,
  device, or telemetry identifier. The endpoint is
  `https://torin2023.github.io/PTT2me/channels/stable.json`. A previously
  verified record may be shown from cache after restart.
- A check never downloads or installs a DMG. Download starts only when the user
  chooses `Скачать` in the update window or the download action in the
  menu. The progress percentage is based on the signed size. Closing the
  window does not stop the download; the installer is offered only after
  verification.
- A fresh installation always uses Full. The running app selects the
  model-free Update only after verifying the exact external model at
  `~/Library/Application Support/PTT2me/models/gigaam-v4-rnnt-v1/`.
  A missing, changed, or invalid model selects Full instead. An app that still
  uses only v3 also selects Full for the transition.
- Replacing `PTT2me.app` does not remove the external model. Full provisions it
  when needed; Update reuses it only after verification.

To install an offered update:

1. Choose `Скачать` in the update window. On older builds, use the menu’s download action.
2. When verification finishes, choose `Открыть DMG и выйти…`.
3. Replace `PTT2me.app` in `/Applications` through Finder.
4. If macOS blocks the ad-hoc-signed build, allow only PTT2me with
   `Всё равно открыть` in Privacy & Security. Do not disable Gatekeeper.
5. Launch the new build and regrant permissions if PTT2me or macOS asks.

## Permissions and launch

PTT2me requires exactly Microphone, Input Monitoring, and Accessibility
permission. Starting with the published 1.1.0 build, launch ordering is fixed:

1. PTT2me verifies or provisions the external model.
2. On the first usable launch of a new version/build/source-commit identity,
   it automatically resets only its Accessibility, Input Monitoring, and
   Microphone decisions.
3. The menu shows `Сброс разрешений…` while this runs. A failure blocks
   dictation and exposes the single targeted action
   `Повторить сброс разрешений`.
4. After a successful reset, grant the same three permissions again in System
   Settings. `Открыть настройки…` opens the pane for the first missing
   permission and can be used repeatedly.

There are no Terminal commands in the normal install or update flow. Closing
PTT2me during manual permission setup does not repeat a completed reset; the
next launch resumes with the first missing permission.

## Stored data and full uninstall

Starting with the published 1.1.0 build, PTT2me keeps:

- the verified model below
  `~/Library/Application Support/PTT2me/models/` (separate folders for v3 and v4);
- the cached signed release record and verified downloaded DMGs below
  `~/Library/Caches/com.ptt2me.app/`;
- trigger, threshold, `Пробел в конце фразы`, last network-check timestamp, and
  `PermissionsResetForBuild` / `PermissionsSetupCompletedForBuild`
  markers in macOS user defaults, normally represented by
  `~/Library/Preferences/com.ptt2me.app.plist`.

To remove PTT2me completely, quit it, remove
`/Applications/PTT2me.app`, `~/Library/Application Support/PTT2me/`,
`~/Library/Caches/com.ptt2me.app/`, and
`~/Library/Preferences/com.ptt2me.app.plist`. Then remove PTT2me from
Accessibility, Input Monitoring, and Microphone in System Settings. Replacing
or deleting the app bundle alone intentionally leaves the external model in
place.

## Privacy

Audio and recognized text are processed locally. PTT2me does not retain audio,
transcripts, recognized text, or dictation history. Update discovery requests
only the signed release record from GitHub Pages and carries no product user,
device, or telemetry identifier. A DMG request to GitHub Release occurs only
after the user's download action.

Recognized text is used temporarily for insertion. Accessibility validates the
focused field and rejects secure input. Ordinary text is placed temporarily on
the full pasteboard and inserted with Command-V so browsers, web editors,
Codex, and native fields receive a normal paste event. Every previous item and
representation is restored unless newer contents were copied during insertion.

## Troubleshooting

- `Требуется восстановление модели`: the external model is missing or
  invalid and this app contains no verified bundled copy. Install the offered
  Full DMG.
- `Ошибка подготовки модели`: provisioning or verification failed. Fix the
  storage problem and choose `Повторить подготовку модели`.
- `Не удалось сбросить разрешения`: choose
  `Повторить сброс разрешений`. Model preparation remains complete and is
  not repeated.
- `Ошибка микрофона`: the input device could not start or stop. Confirm
  Microphone permission and try the next Fn hold.
- `Ошибка Fn`: Input Monitoring is missing or the Fn event tap could not be
  restored. Confirm Input Monitoring permission; PTT2me retries the tap
  periodically.
