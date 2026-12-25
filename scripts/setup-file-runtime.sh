#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
[[ "$(uname -s)" == Darwin ]] || exit 1
umask 077
parent="$HOME/Library/Application Support"
dest="$parent/FinnFileRuntime-v1"
if [[ -e "$dest" || -L "$dest" ]]; then
    echo "Runtime already exists at $dest. Verify it before replacing it." >&2
    exit 1
fi
stage=$(mktemp -d "$parent/.finn-python.XXXXXXXX")
uv python install --no-config --install-dir "$stage/managed" --no-bin 3.12
python=$(find "$stage/managed" -type f -path '*/bin/python3.12' -print -quit)
test -x "$python"
mv "$(dirname "$(dirname "$python")")" "$stage/python"
uv pip install --no-config --python "$stage/python/bin/python3.12" --target "$stage/python/packages" --link-mode copy --only-binary :all: --require-hashes -r runtime/requirements.txt
"$stage/python/bin/python3.12" -I -S -B -c 'import sys; sys.path.insert(0,sys.argv[1]); import openpyxl,docx,pypdf,reportlab,PIL,pptx,defusedxml' "$stage/python/packages"
mv "$stage/python" "$dest"
echo "Installed $dest"
