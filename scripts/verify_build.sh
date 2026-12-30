#!/usr/bin/env bash
# PT bug finder — Complete Verification, Integration Test, 16 KB Alignment Audit
# & Android 17 Compatibility Check Suite (POSIX / Linux / macOS)
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RUST_DIR="$ROOT_DIR/app/src/main/rust"
JNI_OUT_DIR="$ROOT_DIR/app/src/main/jniLibs"
APK_DIR="$ROOT_DIR/app/build/outputs/apk/release"
MIN_API=28
NDK_VERSION="30.0.16248370"

echo "=== [1/6] Locating Android SDK, NDK r30, and build-tools ==="
SDK_DIR="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}"
if [[ -z "$SDK_DIR" || ! -d "$SDK_DIR" ]]; then
  echo "ERROR: Set ANDROID_SDK_ROOT (or ANDROID_HOME) to your Android SDK path." >&2
  exit 1
fi

NDK_DIR="${ANDROID_NDK_HOME:-${NDK_HOME:-$SDK_DIR/ndk/$NDK_VERSION}}"
if [[ ! -d "$NDK_DIR" ]]; then
  echo "ERROR: NDK directory not found at '$NDK_DIR'. Install NDK $NDK_VERSION." >&2
  exit 1
fi

HOST_TAG=""
for candidate in linux-x86_64 darwin-arm64 darwin-x86_64; do
  if [[ -d "$NDK_DIR/toolchains/llvm/prebuilt/$candidate/bin" ]]; then
    HOST_TAG="$candidate"
    break
  fi
done
if [[ -z "$HOST_TAG" ]]; then
  echo "ERROR: Could not locate NDK LLVM prebuilt toolchain under '$NDK_DIR'." >&2
  exit 1
fi

LLVM_OBJDUMP="$NDK_DIR/toolchains/llvm/prebuilt/$HOST_TAG/bin/llvm-objdump"
LLVM_READELF="$NDK_DIR/toolchains/llvm/prebuilt/$HOST_TAG/bin/llvm-readelf"

ZIPALIGN="$(find "$SDK_DIR/build-tools" -maxdepth 2 -type f -name zipalign 2>/dev/null | sort -V | tail -n1 || true)"
if [[ -z "$ZIPALIGN" || ! -x "$ZIPALIGN" ]]; then
  echo "ERROR: zipalign not found under '$SDK_DIR/build-tools'." >&2
  exit 1
fi

export ANDROID_NDK_HOME="$NDK_DIR"
export NDK_HOME="$NDK_DIR"

echo "  SDK:      $SDK_DIR"
echo "  NDK:      $NDK_DIR ($HOST_TAG)"
echo "  zipalign: $ZIPALIGN"

echo "=== [2/6] Rust release tests, strict clippy, and cargo-ndk cross-build ==="
command -v cargo >/dev/null 2>&1 || { echo "ERROR: 'cargo' is not installed or not in PATH." >&2; exit 1; }
command -v cargo-ndk >/dev/null 2>&1 || { echo "ERROR: 'cargo-ndk' is not installed. Run: cargo install cargo-ndk" >&2; exit 1; }

pushd "$RUST_DIR" >/dev/null
cargo test --release
cargo clippy --all-targets -- -D warnings
cargo ndk -t arm64-v8a -t x86_64 --platform "$MIN_API" -o "$JNI_OUT_DIR" build --release
popd >/dev/null

echo "=== [3/6] Building Release APK (AGP 9.5.3 / API 37 / glslc SPIR-V / R8 full mode) ==="
pushd "$ROOT_DIR" >/dev/null
./gradlew assembleRelease --stacktrace
popd >/dev/null

APK_PATH="$(find "$APK_DIR" -maxdepth 1 -type f -name "*.apk" | sort | head -n1 || true)"
if [[ -z "$APK_PATH" || ! -f "$APK_PATH" ]]; then
  echo "ERROR: No release APK found under '$APK_DIR'." >&2
  exit 1
fi
echo "  APK: $APK_PATH"

echo "=== [4/6] Auditing APK jniLibs compression (must be uncompressed / Stored) ==="
TMP_AUDIT="$(mktemp -d)"
trap 'rm -rf "$TMP_AUDIT"' EXIT

python3 - "$APK_PATH" "$TMP_AUDIT" <<'PY'
import sys, zipfile, os

apk_path, out_dir = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(apk_path, "r") as zf:
    so_entries = [info for info in zf.infolist() if info.filename.startswith("lib/") and info.filename.endswith(".so")]
    if not so_entries:
        print("ERROR: APK contains zero native .so libraries!", file=sys.stderr)
        sys.exit(1)

    required = {"libptbugfinder_rust.so", "libptbugfinder_cpp.so", "libc++_shared.so"}
    found_basenames = {os.path.basename(i.filename) for i in so_entries}
    missing = required - found_basenames
    if missing:
        print(f"ERROR: Missing required native libraries in APK: {sorted(missing)}", file=sys.stderr)
        sys.exit(1)

    for info in so_entries:
        if info.compress_type != zipfile.ZIP_STORED:
            print(
                f"ERROR: {info.filename} is compressed (method={info.compress_type}); "
                "must be ZIP_STORED for Android 16 KB page-size direct mapping!",
                file=sys.stderr,
            )
            sys.exit(1)
        dest = os.path.join(out_dir, info.filename)
        os.makedirs(os.path.dirname(dest), exist_ok=True)
        with zf.open(info, "r") as src, open(dest, "wb") as dst:
            dst.write(src.read())
        print(f"  OK [STORED] {info.filename} ({info.file_size} bytes)")
PY

echo "=== [5/6] Auditing 16 KB ELF LOAD alignment & forbidden shared-library deps ==="
FORBIDDEN_REGEX='libGLESv3\.so|libGLESv2\.so|libGLESv1_CM\.so|libEGL\.so|libssl\.so|libcrypto\.so|libvulkan\.so'

while IFS= read -r -d '' SO_FILE; do
  REL="${SO_FILE#$TMP_AUDIT/}"

  LOAD_LINES="$("$LLVM_OBJDUMP" -p "$SO_FILE" | grep -E '^[[:space:]]*LOAD[[:space:]]' || true)"
  if [[ -z "$LOAD_LINES" ]]; then
    echo "ERROR: No LOAD segments found in $REL" >&2
    exit 1
  fi

  while IFS= read -r line; do
    if [[ ! "$line" =~ align[[:space:]]+2\*\*([0-9]+) ]]; then
      echo "ERROR: Could not parse alignment for LOAD segment in $REL: $line" >&2
      exit 1
    fi
    EXP="${BASH_REMATCH[1]}"
    if (( EXP < 14 )); then
      echo "ERROR: 16 KB alignment failure in $REL — found 'align 2**$EXP' (< 2**14): $line" >&2
      exit 1
    fi
  done <<< "$LOAD_LINES"
  echo "  OK [16 KB ALIGN] $REL"

  NEEDED_LIBS="$("$LLVM_READELF" -d "$SO_FILE" | grep -E '\(NEEDED\)' || true)"
  if echo "$NEEDED_LIBS" | grep -Eq "$FORBIDDEN_REGEX"; then
    echo "ERROR: Forbidden legacy/static dependency detected in $REL:" >&2
    echo "$NEEDED_LIBS" | grep -E "$FORBIDDEN_REGEX" >&2
    exit 1
  fi
  echo "  OK [DEPS CLEAN]  $REL (no GLES/EGL/OpenSSL/static libvulkan)"
done < <(find "$TMP_AUDIT/lib" -type f -name "*.so" -print0 | sort -z)

echo "=== [6/6] Verifying APK 16 KB ZIP alignment via zipalign ==="
"$ZIPALIGN" -v -c -P 16 4 "$APK_PATH" >/dev/null
echo "  OK [ZIPALIGN -P 16 4] $APK_PATH"

cat <<'EOF'

===========================================================================
PASS: All Rust tests, clippy, R8 release, 16 KB ELF/APK & dep audits passed!

Ready-to-run ADB Android 17 device verification commands:
  1) Verify device page size (expect 4096 or 16384):
     adb shell getconf PAGE_SIZE

  2) Check Android 17 per-app memory limiter status:
     adb shell am memory-limiter status

  3) Capture a real 10s .perfetto-trace of any target Android app:
     adb shell perfetto --txt -c - -o /data/misc/perfetto-traces/app_bug.perfetto-trace <<'CFG'
     buffers { size_kb: 65536 fill_policy: RING_BUFFER }
     duration_ms: 10000
     data_sources { config { name: "linux.ftrace" ftrace_config {
       ftrace_events: "sched/sched_switch"
       ftrace_events: "sched/sched_waking"
       ftrace_events: "binder/binder_transaction"
       ftrace_events: "binder/binder_transaction_received"
       ftrace_events: "kmem/rss_stat"
       atrace_categories: "gfx" "view" "wm" "am" "dalvik" "binder_driver" "memory"
       atrace_apps: "*"
     } } }
     data_sources { config { name: "android.surfaceflinger.frametimeline" } }
     data_sources { config { name: "android.log" android_log_config { log_ids: LID_DEFAULT log_ids: LID_CRASH } } }
     data_sources { config { name: "linux.process_stats" process_stats_config { scan_all_processes_on_start: true } } }
     CFG

  4) Pull the trace and open it directly in PT bug finder:
     adb pull /data/misc/perfetto-traces/app_bug.perfetto-trace .
     adb push app_bug.perfetto-trace /sdcard/Download/app_bug.perfetto-trace
     adb shell am start -a android.intent.action.VIEW \
       -d "file:///sdcard/Download/app_bug.perfetto-trace" \
       -t "application/octet-stream" \
       -n com.perfetto.ptbugfinder/.MainActivity
===========================================================================
EOF
