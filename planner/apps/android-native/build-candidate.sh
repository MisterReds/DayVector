#!/usr/bin/env bash
# Build a preview with a disposable identity OR an unsigned release candidate.
# No product signing key, signing password or publishing credentials are used.
set -eu -o pipefail
umask 077
mode=${1:?preview or unsigned}
out=$(realpath -m "${2:?new apk output path}")
[[ ! -e "$out" && ! -L "$out" && "$out" == *.apk ]] || { echo 'Choose a new APK path' >&2; exit 2; }
abi=arm64-v8a
triple=aarch64-linux-android
case "$mode" in
  preview|preview-x86_64)
    if [[ "$mode" == preview-x86_64 ]]; then
        abi=x86_64; triple=x86_64-linux-android; mode=preview
    fi
     id=org.misterreds.dayvector.preview; code=1; version=0.2-preview ;;
  unsigned)
    id=${PRODUCT_ID:?explicit product application ID required}
    code=${VERSION_CODE:?explicit versionCode required}
    version=${VERSION_NAME:?explicit versionName required}
    [[ "$id" =~ ^[a-zA-Z][a-zA-Z0-9_]*(\.[a-zA-Z][a-zA-Z0-9_]*)+$ &&
       "$code" =~ ^[1-9][0-9]{0,9}$ && "$code" -le 2100000000 &&
       "$version" =~ ^[0-9][a-zA-Z0-9.+_-]{0,62}$ ]] || { echo 'Invalid release identity' >&2; exit 2; }
    case "$id" in
      *.nativeqa|*.imeprobe|*.phase0|*.preview) echo 'Test identity forbidden' >&2; exit 2 ;;
    esac ;;
  *) echo 'Expected preview or unsigned' >&2; exit 2 ;;
esac
app=$(cd "$(dirname "$0")" && pwd)
cd "$app/../.."
build="${ANDROID_HOME:?}/build-tools/35.0.0"
llvm="${ANDROID_NDK_ROOT:?}/toolchains/llvm/prebuilt/linux-x86_64/bin"
export PATH="${JAVA_HOME:?}/bin:$PATH"
target=${triple//-/_}
export "CARGO_TARGET_${target^^}_LINKER=$llvm/${triple}28-clang"
export "CC_${target}=$llvm/${triple}28-clang" AR="$llvm/llvm-ar"
export CARGO_TARGET_DIR=$(realpath -m "${CARGO_TARGET_DIR:-target}")
# Keep Cargo's selected target flags. Encode each extra flag as one argument,
# including when the build directory contains spaces. Paths in Rust panics
# otherwise disclose the builder's login and the local registry path.
build_native() (
    flag_var="CARGO_TARGET_${target^^}_RUSTFLAGS"
    if [[ -z "${CARGO_ENCODED_RUSTFLAGS:-}" ]]; then
        read -r -a flags <<< "${RUSTFLAGS:-${!flag_var:-}}"
        CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f'; printf '%s' "${flags[*]}")
    fi
    for prefix in "$HOME=/build/home" "${CARGO_HOME:-$HOME/.cargo}=/cargo" "$PWD=/dayvector"; do
        CARGO_ENCODED_RUSTFLAGS="${CARGO_ENCODED_RUSTFLAGS:+$CARGO_ENCODED_RUSTFLAGS$'\x1f'}--remap-path-prefix=$prefix"
    done
    export CARGO_ENCODED_RUSTFLAGS
    cargo build --offline --locked --release -p planner-android-native --target "$triple"
)
build_native
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
mkdir -p "lib/$abi"
so="lib/$abi/libplanner_android_native.so"
"$llvm/llvm-strip" --strip-unneeded -o "$so" "$CARGO_TARGET_DIR/$triple/release/libplanner_android_native.so"
"$llvm/llvm-readelf" -Ws "$so" > symbols.txt
grep -q 'GLOBAL.*ANativeActivity_onCreate' symbols.txt
grep -q 'GLOBAL.*Java_org_misterreds_dayvector_ReminderReceiver_onReceive' symbols.txt
"$llvm/llvm-readelf" -lW "$so" | python3 -c 'import sys; segs=[s.split() for s in sys.stdin if s.lstrip().startswith("LOAD ")]; assert segs and all(int(s[-1],16)>=16384 for s in segs)'
cp -R "$app/res" res
python3 - "$app/AndroidManifest.xml" "$id" "$code" "$version" "$mode" <<'PY'
import sys, xml.etree.ElementTree as ET
src, app_id, code, name, mode = sys.argv[1:]
m = ET.parse(src)
ns = '{http://schemas.android.com/apk/res/android}'
root = m.getroot()
assert root.get('package') == 'org.misterreds.planner.nativeqa'
assert root.find('application').get(ns+'debuggable','false')=='false'
app = root.find('application')
assert app.get(ns+'hasCode')=='true'
target = 'org.misterreds.dayvector.DocumentActivity'
assert any(a.get(ns+'name') == target for a in app.findall('activity'))
launcher = next(a for a in app.findall('activity-alias') if a.get(ns+'name') == 'android.app.NativeActivity')
assert launcher.get(ns+'targetActivity') == target and launcher.get(ns+'exported') == 'true'
assert any(any(a.get(ns+'name') == 'android.intent.action.MAIN' for a in f.findall('action'))
           and any(c.get(ns+'name') == 'android.intent.category.LAUNCHER' for c in f.findall('category'))
           for f in launcher.findall('intent-filter'))
root.set('package',app_id)
root.set(ns+'versionCode',code)
root.set(ns+'versionName',name)
m.write('AndroidManifest.xml',encoding='utf-8')
if mode=='preview':
    strings=ET.parse('res/values/strings.xml')
    strings.find("string[@name='app_name']").text='DayVector Preview'
    strings.write('res/values/strings.xml',encoding='utf-8')
PY
"$build/aapt2" compile --dir res -o res.zip
"$build/aapt2" link -o raw.apk -I "$ANDROID_HOME/platforms/android-35/android.jar" --manifest AndroidManifest.xml res.zip
cargo run --manifest-path "$app/../../tools/activity-dex/Cargo.toml" --offline --locked --release -- "$work/classes.dex"
"$build/dexdump" -c classes.dex
# aapt2 uses a fixed timestamp. Match it and omit UID/GID and extra times.
chmod 0644 "$so" classes.dex
TZ=UTC touch -t 198001010000 "$so" classes.dex
TZ=UTC zip -Xq -0 raw.apk "$so" classes.dex
"$build/zipalign" -f -P 16 4 raw.apk aligned.apk
apk=aligned.apk
if [[ "$mode" == preview ]]; then
    export PREVIEW_PASS=$(openssl rand -hex 24)
    keytool -genkeypair -keystore preview.p12 -storepass:env PREVIEW_PASS -alias preview \
        -dname "CN=DayVector Preview QA" -keyalg RSA -keysize 2048 -validity 90
    "$build/apksigner" sign --ks preview.p12 --ks-pass env:PREVIEW_PASS --ks-key-alias preview --out preview.apk aligned.apk
    unset PREVIEW_PASS
    apk=preview.apk
    "$build/apksigner" verify --verbose --print-certs "$apk"
fi
"$build/zipalign" -c -P 16 4 "$apk"
"$build/aapt2" dump badging "$apk" >badging.txt
grep -F "package: name='$id' versionCode='$code' versionName='$version'" badging.txt
# aapt2 badging omits launchers declared as activity-alias. Check linked XML too.
"$build/aapt2" dump xmltree "$apk" --file AndroidManifest.xml >tree.txt
for entry in 'android.app.NativeActivity' 'org.misterreds.dayvector.DocumentActivity' 'android.intent.action.MAIN' 'android.intent.category.LAUNCHER'; do
    grep -Fq "\"$entry\"" tree.txt
done
! grep -q 'application-debuggable' badging.txt || exit 1
python3 - "$apk" "$so" "$mode" "$(cat "$app/../../tools/activity-dex/pinned.sha256")" <<'PY'
import hashlib,os,re,sys,zipfile
with zipfile.ZipFile(sys.argv[1]) as apk:
    names = apk.namelist()
    assert set(['AndroidManifest.xml','resources.arsc',sys.argv[2]]) <= set(names)
    assert len(set(names))==len(names)
    assert names.count('classes.dex') == 1
    # Only the audited Rust-generated Activity, Service, BackHandler and Receiver are permitted.
    assert hashlib.sha256(apk.read('classes.dex')).hexdigest() == sys.argv[4]
    for name in names:
        if name == 'classes.dex':
            continue
        assert not name.lower().endswith(('.dex','.jar','.class','.cdex')), name
        assert name in {'AndroidManifest.xml','resources.arsc',sys.argv[2]} or name.startswith(('res/', 'META-INF/')),name
        b=apk.read(name)
        if name == sys.argv[2] and sys.argv[3] == 'unsigned':
            home = os.path.expanduser('~')
            if home not in {'', '/', '~'} and os.fsencode(home + '/') in b:
                raise SystemExit('Builder home directory found in release candidate.')
            # A shared Cargo target can contain a local integration-test build.
            for url in (b'https://auth.openai.com/api/accounts/authorize',
                        b'https://auth.openai.com/api/accounts/oauth/token',
                        b'https://api.openai.com/v1'):
                if url not in b:
                    raise SystemExit('Missing production ChatGPT endpoint. Rebuild in a clean target directory.')
            if b'https://huggingface.co/lmz/candle-whisper/resolve/' not in b or b'http://127.0.0.1:18783' in b:
                raise SystemExit('Unexpected voice model source in release candidate.')
            if b'https://huggingface.co/handy-computer/gigaam-v3-e2e-ctc-gguf/resolve/' not in b or re.search(rb'http://127[.]0[.]0[.]1:1878[345]', b):
                raise SystemExit('Unexpected GigaAM source in release candidate.')
            if re.search(rb'http://127[.]0[.]0[.]1:[0-9]+/(?:api/accounts|v1)', b):
                raise SystemExit('Test service found in release candidate.')
        assert not re.search(rb'(?:dex\n|cdex)[0-9]{3}\0|android[/\.]webkit[/\.]WebView',b),name
    print('Verified native ABI, pinned Rust-generated Activity, Service, BackHandler and Receiver DEX and no WebView signature.')
PY
mkdir -p "$(dirname "$out")"
(set -C; cat "$apk" > "$out")
sha256sum "$out"
