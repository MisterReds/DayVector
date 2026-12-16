#!/usr/bin/env bash
# Build an owner-local archive: no checkout metadata, databases, tokens or signing keys.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
[[ $(uname -sm) == 'Linux x86_64' ]] || { echo 'Build on Linux x86_64' >&2; exit 1; }
target="${CARGO_TARGET_DIR:-$PWD/apps/server/target}"
mkdir -p "$target"
target=$(realpath "$target")
name=DayVector-server-linux-x86_64
out=$target/$name.tar.gz
[[ ! -e "$out" && ! -L "$out" ]] || { echo 'Archive exists; choose a fresh CARGO_TARGET_DIR' >&2; exit 1; }
export CARGO_PROFILE_RELEASE_STRIP=symbols
cargo_home=${CARGO_HOME:-$HOME/.cargo}
cache_root=${DAYVECTOR_BUILD_CACHE_ROOT:-$cargo_home}
[[ $cache_root == /* && $cache_root != / ]] || { echo 'Invalid build cache root.' >&2; exit 1; }
export RUSTFLAGS="--remap-path-prefix=$PWD=/dayvector --remap-path-prefix=$HOME=/private --remap-path-prefix=$cache_root=/toolchain"
cargo build --manifest-path apps/server/Cargo.toml --target-dir "$target" --release --locked
exe=$target/release/dayvector-server
if grep -aFq -- "$HOME/" "$exe" || grep -aFq -- "$PWD/" "$exe" || grep -aFq -- "${CARGO_HOME:-$HOME/.cargo}/" "$exe"; then
    echo 'Refusing to package a binary containing local source or cache paths.' >&2
    exit 1
fi
stage=$(mktemp -d "$target/.bundle.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
base=$stage/$name
install -Dm755 "$exe" "$base/dayvector-server"
cargo metadata --manifest-path apps/server/Cargo.toml --locked --format-version 1 \
    --filter-platform x86_64-unknown-linux-gnu | python3 -B deploy/collect-cargo-notices.py "$base/third-party"
{
    printf 'Linux x86_64. Server ELF shared libraries:\n'
    readelf -d "$exe" | awk '/NEEDED/{ print $NF }'
    printf 'Required minimum glibc ABI: '
    readelf --version-info "$exe" | grep -Eo 'GLIBC_[0-9.]+' | LC_ALL=C sort -Vu | tail -1
} >"$base/PLATFORM.txt"
for item in deploy/{dayvector.py,Caddyfile,README.md} integrations/hermes/{server.py,README.md,uv.lock,pyproject.toml,hermes-config.example.yaml}; do
    install -Dm644 "$item" "$base/planner/$item"
done
cat >"$base/dayvector" <<'LAUNCHER'
#!/bin/sh
set -eu
base=$(CDPATH='' cd -P -- "$(dirname -- "$0")" && pwd)
exec python3 -B "$base/planner/deploy/dayvector.py" --server-binary "$base/dayvector-server" "$@"
LAUNCHER
chmod 755 "$base/dayvector"
cat >"$base/START.md" <<'GUIDE'
# DayVector · сервер для Linux x86_64

Запустите в распакованной папке: `./dayvector run`.
Ожидаемый адрес: `READY 127.0.0.1:4088`. Выход: Ctrl+C.
Сервер не открывает доступ по сети. Для локальных задач в Android он не нужен.

Нужны Linux x86_64, glibc не старее версии на компьютере сборки,
libgcc, Python 3.11+ со SQLite 3.38+ и база часовых поясов.
Точный минимум glibc и список системных библиотек см. в PLATFORM.txt.
Для Hermes дополнительно нужны uv и Python 3.12+.
Компилятор Rust, Android SDK и контейнеры не требуются.

[Уведомления о лицензиях зависимостей](third-party/README.md).

[Телефон, HTTPS, Hermes, резервирование](planner/deploy/README.md).
В этой инструкции запускайте `./dayvector` вместо
`python3 planner/deploy/dayvector.py`. Не перемещайте папку после настройки
Hermes: конфигурация хранит абсолютные пути. Команды сборки и тестов в конце
инструкции относятся только к исходникам, в архив не входят.
GUIDE
( cd "$base"; find . -type f ! -name SHA256SUMS -print0 | LC_ALL=C sort -z | xargs -0 sha256sum > SHA256SUMS )
tar -C "$stage" --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -cf - "$name" | gzip -n > "$stage/package.tar.gz"
ln "$stage/package.tar.gz" "$out"
sha256sum "$out"
