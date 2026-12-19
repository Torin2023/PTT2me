#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd -P)"
RUNNER="$REPO_ROOT/scripts/test-shell-contracts.sh"
WORKFLOW="$REPO_ROOT/.github/workflows/ci.yml"
PAGES_WORKFLOW="$REPO_ROOT/.github/workflows/pages.yml"

[[ -x "$RUNNER" ]] || {
    echo "shell contract runner is missing or not executable: $RUNNER" >&2
    exit 1
}

EXPECTED_TESTS='tests/model_bundle_variants.sh
tests/app_icon_contract.sh
tests/pages_artifact_contract.sh
tests/release_preflight.sh
tests/release_builder_contracts.sh
tests/verify_release_artifacts.sh
tests/release_ci_contracts.sh
tests/release_documentation.sh'
ACTUAL_TESTS="$(sed -n -E 's/^[[:space:]]*bash[[:space:]]+(tests\/[A-Za-z0-9_.-]+\.sh)[[:space:]]*$/\1/p' "$RUNNER")"
[[ "$ACTUAL_TESTS" == "$EXPECTED_TESTS" ]] || {
    echo "shell contract runner has an unexpected test list:" >&2
    printf '%s\n' "$ACTUAL_TESTS" >&2
    exit 1
}

RUST_TEST_LINE="$(grep -n -F 'run: cargo test --all-targets --features test-support -- --test-threads=1' "$WORKFLOW" | cut -d: -f1)"
SHELL_TEST_LINE="$(grep -n -F 'run: bash scripts/test-shell-contracts.sh' "$WORKFLOW" | cut -d: -f1)"
[[ -n "$RUST_TEST_LINE" && -n "$SHELL_TEST_LINE" ]] || {
    echo "CI must contain both Rust and shell contract test steps" >&2
    exit 1
}
[[ "$RUST_TEST_LINE" -lt "$SHELL_TEST_LINE" ]] || {
    echo "CI must run shell contracts after the Rust test step" >&2
    exit 1
}

for required in \
    '    name: Format, test, lint, and audit' \
    '    needs: scope' \
    '    if: always()' \
    '          test "$SCOPE_RESULT" = success' \
    '          case "$RUST_AFFECTED:$SITE_SELECTED" in' \
    '          fetch-depth: 0' \
    '        run: python3 -B scripts/ci-validation.py scope' \
    '        run: python3 -B scripts/ci-validation.py reuse' \
    '        run: python3 -B scripts/ci-validation.py record' \
    '        run: bash scripts/cloud-setup.sh' \
    '  actions: read' \
    'actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4.6.2' \
    '          if-no-files-found: error'; do
    grep -Fq -- "$required" "$WORKFLOW" || {
        echo "CI is missing required validation behavior: $required" >&2
        exit 1
    }
done

if grep -Eq '^[[:space:]]+(paths|paths-ignore|continue-on-error):' "$WORKFLOW"; then
    echo "required CI must not disappear through path filters or ignore failures" >&2
    exit 1
fi

# Setup is the one fresh strict audit in a full CI run.
grep -Fq 'cargo audit --deny warnings' "$REPO_ROOT/scripts/cloud-setup.sh"
if grep -Fq 'run: cargo audit --no-fetch' "$WORKFLOW"; then
    echo "CI repeats the audit already performed by cloud-setup" >&2
    exit 1
fi

for required in \
    '      - site/**' \
    'npm ci' \
    'npm test' \
    'npm run lint' \
    'npm run export:pages' \
    'scripts/assemble-pages-artifact.sh site/pages-dist updates pages-artifact' \
    'path: pages-artifact'; do
    grep -Fq -- "$required" "$PAGES_WORKFLOW" || {
        echo "Pages workflow is missing required site publication behavior: $required" >&2
        exit 1
    }
done

PAGES_NATIVE_LINE="$(grep -n -F 'run: bash scripts/prepare-sherpa-runtime.sh' "$PAGES_WORKFLOW" | cut -d: -f1)"
PAGES_VERIFY_LINE="$(grep -n -F 'name: Verify signature, artifacts, and required model manifest' "$PAGES_WORKFLOW" | cut -d: -f1)"
[[ "$PAGES_NATIVE_LINE" =~ ^[0-9]+$ && "$PAGES_VERIFY_LINE" =~ ^[0-9]+$ && "$PAGES_NATIVE_LINE" -lt "$PAGES_VERIFY_LINE" ]] || {
    echo "Pages must prepare the verified native runtime before manifest verification" >&2
    exit 1
}

for action_pin in \
    'actions/upload-pages-artifact@fc324d3547104276b827a68afc52ff2a11cc49c9 # v5' \
    'actions/deploy-pages@368f82528645a54fb793d4d04e342629a3f51346 # v5'; do
    grep -Fq -- "$action_pin" "$PAGES_WORKFLOW" || {
        echo "Pages workflow is missing current pinned action: $action_pin" >&2
        exit 1
    }
done

echo "Release CI contract checks passed"
