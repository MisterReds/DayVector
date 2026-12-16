#!/usr/bin/env bash
# Build an isolated two-version QA pair and an ARM64 sibling. No release key.
set -euo pipefail
umask 077
out=$(realpath -m "${1:?fresh QA directory}")
mkdir -m 700 "$out"
work=$(mktemp -d "$out/build.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 RUSTUP_TOOLCHAIN=1.100.1
export PLANNER_QA_KEYSTORE="$work/pair.p12"
PLANNER_QA_STOREPASS=$(openssl rand -hex 20)
export PLANNER_QA_STOREPASS
keytool -genkeypair -keystore "$PLANNER_QA_KEYSTORE" -storepass:env PLANNER_QA_STOREPASS \
    -alias planner-qa -dname "CN=DayVector Base QA" -keyalg RSA -keysize 2048 -validity 3
for code in 1 2; do
    root="$work/$code"
    mkdir "$root"
    revision=735684d
    if [[ "$code" = 2 ]]; then revision=${2:-HEAD}; fi
    git -C .. archive "$revision:planner" | tar -xf - -C "$root"
    git rev-parse "$revision" > "$out/$code.rev"
    sed -i -e "s/android:versionCode=\"1\"/android:versionCode=\"$code\"/" \
      -e 's/<application /<application android:debuggable="true" /' "$root/apps/android-native/AndroidManifest.xml"
    find "$root" -name '*.rs' -exec touch {} +
    bash "$root/apps/android-native/build-qa-apk.sh" "$out/$code-x86_64.apk" x86_64
    if [[ "$code" = 2 ]]; then
        bash "$root/apps/android-native/build-qa-apk.sh" "$out/$code-arm64-v8a.apk" arm64-v8a
    fi
done
