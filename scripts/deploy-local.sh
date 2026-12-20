#!/usr/bin/env bash
# Publish main and update the existing native systemd user service.
# Usage: ./scripts/deploy-local.sh "commit message" [repo-relative paths...]
# Run without arguments from a clean checkout to retry a push or deployment.
set -euo pipefail
cd "$(dirname "$0")/.."

die() { echo "$*" >&2; exit 1; }
unit=llm-proxy.service
bin="$HOME/.local/bin/llm-proxy"
port=${LLM_PROXY_PORT:-18765}
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"

running_installed_binary() {
    local pid
    pid=$(systemctl --user show "$unit" --property=MainPID --value) || return 1
    [[ /proc/$pid/exe -ef "$bin" ]]
}

check_health() {
    curl -q --noproxy '*' --fail --silent --max-time 2 "http://127.0.0.1:$port/health" |
        python3 -c '
import json, sys
status = json.load(sys.stdin)
print("ready =", status["ready"])
sys.exit(status["status"] != "ok")
' 2>/dev/null
}

restart_and_check() {
    systemctl --user restart "$unit" || return 1
    for attempt in {1..30}; do
        if running_installed_binary && check_health; then
            return 0
        fi
        sleep 0.3
    done
    return 1
}

if [[ ${1:-} == --help ]]; then
    echo 'Usage: ./scripts/deploy-local.sh ["commit message" [paths...]]'
    echo 'Use staged changes or pass paths from the repo root. Omit all arguments to redeploy clean main.'
    exit 0
fi
[[ $(git branch --show-current) == main ]] || die "Run from main."
[[ $port =~ ^[1-9][0-9]{0,4}$ && $port -le 65535 ]] || die "Invalid LLM_PROXY_PORT."
[[ -x $bin && ! -L $bin ]] || die "Expected a native install at $bin."
running_installed_binary || die "Check the running service and its binary path."
command -v curl >/dev/null
command -v python3 >/dev/null

if (( $# > 1 )); then
    git diff --cached --quiet || die "Already staged changes. Pass just the commit message."
    git add -- "${@:2}"
fi
if git diff --cached --quiet; then
    (( $# == 0 )) || die "Stage changes or supply paths after the commit message."
else
    [[ -n ${1:-} ]] || die "Supply a commit message for staged changes."
fi

# Only publish the tree that passed the local checks.
git diff --cached --check
tree=$(git write-tree)
check_tree() {
    [[ $(git write-tree) == "$tree" ]] && git diff --quiet "$tree" &&
        [[ -z $(git ls-files --others --exclude-standard) ]] ||
        die "The checkout differs from the staged tree. Check git status."
}
check_tree
./scripts/check-local.sh
check_tree
if (( $# )); then
    git commit -m "$1"
fi
revision=$(git rev-parse HEAD)
[[ $(git rev-parse "$revision^{tree}") == "$tree" ]] || die "Committed tree changed during checks."

work=$(mktemp -d "$HOME/.local/bin/.llm-proxy.XXXXXXXX")
cleanup() {
    for file in "$work/new" "$work/old"; do
        if [[ -f $file ]]; then rm -- "$file"; fi
    done
    rmdir "$work"
}
trap cleanup EXIT
install -m 755 "$CARGO_TARGET_DIR/release/llm-proxy" "$work/new"
cp -p "$bin" "$work/old"
git push origin "$revision:refs/heads/main"
mv -T "$work/new" "$bin"
if ! restart_and_check; then
    echo "Restart or health check failed. Restoring the previous binary." >&2
    mv -T "$work/old" "$bin"
    restart_and_check || die "Rollback failed. Check $unit."
    die "Previous binary restored. The commit remains on origin/main."
fi
echo "Deployed $revision to $unit."
