#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
#
# SPDX-License-Identifier: Apache-2.0

# Build test_apps/smoke for each chip and run it in esp-emu.
#
# A standalone counterpart of the emulator's own Rust smoke suite, for places
# without that harness (the public release mirror runs it against every published
# esp-emu binary with the ESP-IDF master docker image). Pass = the app's
# final `RESULT_SUMMARY:` line reports failed=0.
#
# Usage:
#   test_apps/run_smoke.sh [--esp-emu PATH] [--chips esp32c3,esp32c6,...]
#                          [--idf-docker IMAGE | --idf-path DIR]
#                          [--timeout SECS] [--out DIR]
#                          [--list-chips]
#
# Defaults: esp-emu from PATH ($ESP_EMU), docker image espressif/idf:latest
# ($ESP_EMU_IDF_DOCKER; $IDF_PATH is used instead when set and no image is
# given), every chip this IDF and esp-emu both know, 240 s per chip, ./out.
# A requested chip the IDF cannot build for is reported as SKIP, not FAIL.
# An unreachable IDF backend (docker or --idf-path) is a usage error (exit 2).
#
# Exits 0 only when at least one chip actually ran and every run passed.
# An unknown --chips name is a usage error (exit 2). When every requested chip
# is skipped the script fails (exit 1), so a typo cannot look like a pass.
#
# Needs: esp-emu >= 0.46 (--no-panic-intercept: the app's watchdog phase
# panics on purpose and must reboot), docker or a sourced ESP-IDF, rsync.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP="$HERE/smoke"
ALL_CHIPS=(esp32 esp32c3 esp32c5 esp32c6 esp32h2 esp32p4 esp32s2 esp32s3 esp32s31)

EMU="${ESP_EMU:-esp-emu}"
IMAGE="${ESP_EMU_IDF_DOCKER:-}"
IDF_DIR="${IDF_PATH:-}"
CHIPS=""
TIMEOUT=240
OUT="$PWD/out"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --esp-emu)    EMU="$2"; shift 2 ;;
        --chips)
            if [[ $# -lt 2 || -z "$2" ]]; then
                echo "error: --chips needs an argument" >&2
                exit 2
            fi
            CHIPS="${2//,/ }"
            if [[ -z "${CHIPS//[[:space:]]/}" ]]; then
                echo "error: --chips needs a non-empty chip list" >&2
                exit 2
            fi
            shift 2 ;;
        --idf-docker) IMAGE="$2"; IDF_DIR=""; shift 2 ;;
        --idf-path)   IDF_DIR="$2"; IMAGE=""; shift 2 ;;
        --timeout)    TIMEOUT="$2"; shift 2 ;;
        --out)        OUT="$2"; shift 2 ;;
        --list-chips)
            printf '%s\n' "${ALL_CHIPS[@]}"
            exit 0 ;;
        -h|--help)    sed -n '2,30p' "$0"; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

# Reject unknown chip names before touching docker, the IDF tree or the
# emulator. A typo used to reach the SKIP path and exit 0.
if [[ -n "$CHIPS" ]]; then
    set -f
    for chip in $CHIPS; do
        known=false
        for c in "${ALL_CHIPS[@]}"; do
            if [[ "$chip" == "$c" ]]; then known=true; break; fi
        done
        if [[ "$known" != true ]]; then
            echo "error: unknown chip '$chip'" >&2
            echo "valid chips: ${ALL_CHIPS[*]}" >&2
            exit 2
        fi
    done
fi

[[ -n "$IMAGE" || -n "$IDF_DIR" ]] || IMAGE="espressif/idf:latest"
mkdir -p "$OUT"; OUT="$(cd "$OUT" && pwd)"

# Run an idf.py command line, in docker (repo path bind-mounted as itself, like
# the emulator's own Rust suites do) or against a sourced ESP-IDF.
idf() {
    if [[ -n "$IMAGE" ]]; then
        docker run --rm -u "$(id -u):$(id -g)" -e HOME=/tmp \
            -v "$OUT:$OUT" -w "$OUT" "$IMAGE" bash -c "$1"
    else
        bash -c "source '$IDF_DIR/export.sh' >/dev/null && $1"
    fi
}

command -v "$EMU" >/dev/null || { echo "esp-emu not found: $EMU" >&2; exit 2; }
if ! emu_help="$("$EMU" --help 2>&1)"; then
    echo "error: cannot run '$EMU --help'" >&2
    printf '%s\n' "$emu_help" | tail -5 >&2
    exit 2
fi
if ! grep -q -- '--no-panic-intercept' <<< "$emu_help"; then
    echo "$EMU is too old: needs --no-panic-intercept (esp-emu >= 0.46)" >&2
    exit 2
fi
if ! emu_version="$("$EMU" --version 2>&1)"; then
    echo "error: '$EMU --version' failed" >&2
    printf '%s\n' "$emu_version" | tail -5 >&2
    exit 2
fi
echo "esp-emu: $(printf '%s\n' "$emu_version" | sed -n '1p')"

# Fail here, with a message, if the IDF backend cannot be reached. Without
# these checks `set -e` plus pipefail killed the script inside the command
# substitution below, before any diagnostic was printed.
if [[ -n "$IMAGE" ]]; then
    command -v docker >/dev/null 2>&1 || {
        echo "error: docker not found; pass --idf-path DIR to use a local ESP-IDF" >&2
        exit 2
    }
    docker info >/dev/null || {
        echo "error: cannot talk to the docker daemon (not running, or no permission)" >&2
        echo "       start docker, fix permissions, or pass --idf-path DIR" >&2
        exit 2
    }
    IDF_BACKEND="docker image $IMAGE"
else
    if [[ ! -f "$IDF_DIR/export.sh" ]]; then
        echo "error: no export.sh in '$IDF_DIR'; pass --idf-path DIR or --idf-docker IMAGE" >&2
        exit 2
    fi
    IDF_BACKEND="ESP-IDF at $IDF_DIR"
fi

if ! idf_version="$(idf 'idf.py --version')"; then
    echo "error: 'idf.py --version' failed via $IDF_BACKEND" >&2
    echo "       check the backend and try again" >&2
    exit 2
fi
echo "IDF:     $(printf '%s\n' "$idf_version" | tail -1)"

if ! targets="$(idf 'idf.py --preview --list-targets')"; then
    echo "error: 'idf.py --preview --list-targets' failed via $IDF_BACKEND" >&2
    exit 2
fi
SUPPORTED=" $(printf '%s\n' "$targets" | tr '\n' ' ') "
if [[ -z "${SUPPORTED// /}" ]]; then
    echo "error: $IDF_BACKEND reported no supported targets" >&2
    exit 2
fi
[[ -n "$CHIPS" ]] || CHIPS="${ALL_CHIPS[*]}"

declare -A RESULT
ran=0
passed=0
skipped=0
fail_count=0
for chip in $CHIPS; do
    if [[ "$SUPPORTED" != *" $chip "* ]]; then
        RESULT[$chip]="SKIP (not a target of this IDF)"
        skipped=$((skipped + 1))
        continue
    fi
    dir="$OUT/smoke-$chip"
    rsync -a --delete --exclude=build/ --exclude=sdkconfig --exclude=sdkconfig.old \
        --exclude=managed_components/ --exclude=dependencies.lock "$APP/" "$dir/"
    echo "=== $chip: building"
    if ! idf "idf.py -C '$dir' --preview set-target $chip >'$dir/build.log' 2>&1 && \
              idf.py -C '$dir' build >>'$dir/build.log' 2>&1 && \
              idf.py -C '$dir' merge-bin -o '$dir/build/merged.bin' >>'$dir/build.log' 2>&1"; then
        RESULT[$chip]="FAIL (build; see $dir/build.log)"; fail_count=$((fail_count + 1))
        tail -20 "$dir/build.log"; continue
    fi
    ran=$((ran + 1))
    # A blank 8 MiB SD card for the app's sd_card case, where this esp-emu
    # has --sd: in the SDMMC host's slot on the chips with the host, else on
    # SPI2 with the chip select the app drives (SD_SPI_CS_GPIO).
    sd=()
    if "$EMU" --help 2>/dev/null | grep -q -- '--sd '; then
        truncate -s 8M "$dir/sd.img"
        case "$chip" in
            esp32|esp32p4|esp32s3|esp32s31) sd=(--sd "$dir/sd.img") ;;
            *) sd=(--sd "$dir/sd.img,cs=3") ;;
        esac
    fi
    echo "=== $chip: running"
    "$EMU" --chip "$chip" --firmware "$dir/build/merged.bin" --elf "$dir/build/emu_test.elf" \
        --no-panic-intercept --timeout "${TIMEOUT}s" --exit-on 'RESULT_SUMMARY:' \
        "${sd[@]}" > "$dir/emu.log" 2>&1 || true
    summary="$(grep -o 'RESULT_SUMMARY: .*' "$dir/emu.log" | tail -1 || true)"
    # The sd_card case passes without a card, so with one it must say it
    # used it.
    if (( ${#sd[@]} )) && ! grep -q 'sd_card: .* read back' "$dir/emu.log"; then
        RESULT[$chip]="FAIL (the sd_card case did not reach the card; see $dir/emu.log)"
        fail_count=$((fail_count + 1))
    elif [[ "$summary" == *"failed=0"* ]]; then
        RESULT[$chip]="PASS ($summary)"
        passed=$((passed + 1))
    else
        RESULT[$chip]="FAIL (${summary:-no RESULT_SUMMARY within ${TIMEOUT}s}; see $dir/emu.log)"
        fail_count=$((fail_count + 1))
        grep -E "FAIL|Firmware abort|Guru|Timeout reached" "$dir/emu.log" | tail -10 || true
    fi
done

echo
echo "smoke results:"
for chip in $CHIPS; do printf '  %-9s %s\n' "$chip" "${RESULT[$chip]}"; done
echo
echo "summary: ran=$ran passed=$passed failed=$fail_count skipped=$skipped"
if (( ran == 0 && fail_count == 0 )); then
    echo "error: no chip was actually tested; every requested chip was skipped" >&2
    exit 1
fi
if (( fail_count > 0 )); then
    exit 1
fi
exit 0
