#!/bin/sh
# Edit the active Compose project's config without copying its account store.
set -eu
cd "$(dirname "$0")/.."
umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# A one-off container also works when a bad config prevents normal startup.
volume_shell() {
    docker compose run --rm --no-deps -T --entrypoint sh proxy -ec "$@"
}

volume_shell '
    cd "$LLM_PROXY_STATE_DIR"
    if test -f config.toml; then cat config.toml; fi
' > "$work/original"
if test -s "$work/original"; then
    cp "$work/original" "$work/config.toml"
else
    cat docs/config/.local/state/llm-proxy/config.toml.example > "$work/config.toml"
fi
"${EDITOR:-nano}" "$work/config.toml"
test -s "$work/config.toml" || { echo "Empty config. No changes applied." >&2; exit 1; }
if cmp -s "$work/original" "$work/config.toml"; then
    exit 0
fi

original=$(sha256sum < "$work/original")
volume_shell '
    cd "$LLM_PROXY_STATE_DIR"
    exec 9<.
    flock 9
    current=config.toml
    test -f "$current" || current=/dev/null
    if test "$(sha256sum < "$current")" != "$1"; then
        echo "Config changed during editing. Reopen it and retry." >&2
        exit 1
    fi
    tmp=$(mktemp config.toml.XXXXXX)
    trap "rm -f $tmp" EXIT
    cat > "$tmp"
    test -s "$tmp"
    mv "$tmp" config.toml
' sh "$original" < "$work/config.toml"
docker compose restart proxy
