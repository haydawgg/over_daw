#!/usr/bin/env sh
# Builds OverDAW's built-in plug-ins as OverDAW.clap so other CLAP hosts can use them.
# OverDAW itself does not need this; the plug-ins are compiled into the app.
set -eu
cd "$(dirname "$0")/.."
dest="${1:-$HOME/.clap}"

mkdir -p "$dest"
case "$(uname)" in
  Darwin) echo "macOS needs a .clap bundle directory; this helper only handles Linux" >&2; exit 1 ;;
  *) lib=target/release/liboverdaw_clap.so ;;
esac
cargo build --release -p overdaw-clap
cp "$lib" "$dest/OverDAW.clap"
echo "Installed $dest/OverDAW.clap"
