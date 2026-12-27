#!/usr/bin/env bash
# QA-only package. This script must not produce a redistributable release.
set -euo pipefail
: "${ANDROID_HOME:?Point to Android SDK (platform 35 and build-tools 35.0.0)}"
: "${ANDROID_NDK_ROOT:?Point to Android NDK}"
: "${JAVA_HOME:?Point to JDK}"
: "${PLANNER_QA_KEYSTORE:?Point to a private QA-only .p12 (alias planner-qa)}"
: "${PLANNER_QA_STOREPASS:?Pass the non-production signing password in an environment variable}"
out=$(realpath -m "${1:-target/takt-dnya-nativeqa.apk}")
arch=${2:-arm64-v8a}
case $arch in
    arm64-v8a) triple=aarch64-linux-android ;;
    x86_64) triple=x86_64-linux-android ;;
    *) printf 'Unknown ABI: %s\n' "$arch" >&2; exit 2 ;;
esac
app=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
cd "$app/../.."
build="$ANDROID_HOME/build-tools/35.0.0"
llvm="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin"
case $arch in
    arm64-v8a) export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$llvm/${triple}28-clang"
               export CC_aarch64_linux_android="$llvm/${triple}28-clang" ;;
    x86_64) export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="$llvm/${triple}28-clang"
            export CC_x86_64_linux_android="$llvm/${triple}28-clang" ;;
esac
# Explicitly use the NDK archiver through cc-rs (bundled SQLite).
export AR="$llvm/llvm-ar"
export CARGO_TARGET_DIR=$(realpath -m "${CARGO_TARGET_DIR:-target}")
export PATH="$JAVA_HOME/bin:$PATH"
cargo build --locked --release -p planner-android-native --target "$triple"

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
mkdir -p "lib/$arch"
so="lib/$arch/libplanner_android_native.so"
"$llvm/llvm-strip" --strip-unneeded -o "$so" "$CARGO_TARGET_DIR/$triple/release/libplanner_android_native.so"
"$llvm/llvm-readelf" -Ws "$so" > symbols.txt
grep -q 'GLOBAL.*ANativeActivity_onCreate' symbols.txt
grep -q 'GLOBAL.*Java_org_misterreds_dayvector_ReminderReceiver_onReceive' symbols.txt
"$llvm/llvm-readelf" -lW "$so" | python3 -c 'import sys; segs=[s.split() for s in sys.stdin if s.lstrip().startswith("LOAD ")]; assert segs and all(int(s[-1],16)>=16384 for s in segs)'
"$build/aapt2" compile --dir "$app/res" -o res.zip
"$build/aapt2" link -o unsigned.apk -I "$ANDROID_HOME/platforms/android-35/android.jar" --manifest "$app/AndroidManifest.xml" res.zip
cargo run --manifest-path "$app/../../tools/activity-dex/Cargo.toml" --offline --locked --release -- "$work/classes.dex"
"$build/dexdump" -c classes.dex
zip -q -0 unsigned.apk "$so" classes.dex
"$build/zipalign" -f -P 16 4 unsigned.apk aligned.apk
"$build/apksigner" sign --ks "$PLANNER_QA_KEYSTORE" --ks-pass env:PLANNER_QA_STOREPASS --ks-key-alias planner-qa --out final.apk aligned.apk
"$build/apksigner" verify --verbose final.apk
"$build/zipalign" -c -P 16 4 final.apk
python3 - final.apk "$so" "$(cat "$app/../../tools/activity-dex/pinned.sha256")" <<'PY'
import hashlib, re, sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as apk:
    names = apk.namelist()
    assert {'AndroidManifest.xml', 'resources.arsc', sys.argv[2]} <= set(names)
    assert names.count('classes.dex') == 1
    assert len(set(names)) == len(names)
    # The QA and release builds must use the same audited Rust-generated DEX.
    assert hashlib.sha256(apk.read('classes.dex')).hexdigest() == sys.argv[3]
    for name in names:
        if name == 'classes.dex':
            continue
        assert not name.lower().endswith(('.dex','.jar','.class','.cdex')), name
        assert name in {'AndroidManifest.xml', 'resources.arsc', sys.argv[2]} or name.startswith(('res/', 'META-INF/')), name
        assert not re.search(rb'(?:dex\n|cdex)[0-9]{3}\0|android[/\.]webkit[/\.]WebView', apk.read(name)), name
    print('APK entry allowlist and DEX signature scan passed.')
PY
mkdir -p -- "$(dirname -- "$out")"
install -m 0644 final.apk "$out"
sha256sum "$out"
