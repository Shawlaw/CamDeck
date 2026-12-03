#!/bin/zsh
cd "$(dirname "$0")"
export PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:$PATH"
export DYLD_FALLBACK_LIBRARY_PATH="/opt/homebrew/lib:/usr/local/lib:$DYLD_FALLBACK_LIBRARY_PATH"
if [ -x "./.venv-mac/bin/python" ]; then
    exec ./.venv-mac/bin/python desktop_app.py "$@"
else
    exec python3 server.py "$@"
fi
