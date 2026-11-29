#!/bin/bash
# Lantern updater — fetch, rebuild, reinstall. One script, two ways in.
#
#   lantern-update                 check, then rebuild and install
#   lantern-update --check         report only, change nothing
#   update.sh --handoff <repo> <data-dir>
#                                  what the app's Update button hands off to
#
# Why the fetching lives here and not in the app: invariant 7. The app never
# opens a connection off the local link on its own — no polling at launch, no
# telemetry — because an app that phones GitHub reveals who runs Lantern, from
# which address, and how often. That promise is kept by putting every network
# step in this script, which runs only when a person asks for it: from a
# terminal, or by clicking Update and confirming.
#
# --handoff exists because installing replaces the binaries the app and engine
# are running from, and on Linux you cannot write to a busy executable at all.
# In that mode this script is deliberately orphaned by the engine: the app
# quits, this keeps going, and it reopens Lantern when the build is done.
#
# Two rules, in both modes:
#   • uncommitted work is never touched — a dirty tree stops everything;
#   • fast-forward only — a merge commit made behind someone's back, or a
#     divergence resolved by a script, is not this tool's decision to make.
set -u

# GUI-launched updaters (Finder on macOS, desktop autostart on Linux) inherit
# a stripped PATH; include standard toolchain locations before checking tools.
export PATH="/opt/homebrew/bin:/usr/local/bin:$HOME/.cargo/bin:$PATH"

MODE=install
case "${1:-}" in
    --check)   MODE=check;   shift ;;
    --handoff) MODE=handoff; shift ;;
esac

# install.sh rewrites __REPO__ to the checkout it was run from.
REPO="${1:-${LANTERN_SRC:-__REPO__}}"
DATA="${2:-${LANTERN_DATA_DIR:-$HOME/.lantern}}"
STATE="$DATA/update.state"
STARTED="$(date +%s)"

mkdir -p "$DATA"

bold() { printf '\033[1m%s\033[0m\n' "$*"; }

# git's advice lines are written for a person mid-rebase at a terminal. Folded
# into a one-line banner in the app they read as "hint: hint: hint:" and bury
# the actual reason, so they are dropped from anything shown to a person —
# the full output still goes to the log above.
strip_hints() { printf '%s' "$1" | grep -v '^hint:' || true; }

# The state file is how the app finds out how an update went: it quits partway
# through its own update, so the run that comes next reads this. One writer,
# one shape, so the parser in core::update stays five flat fields. Message text
# is squeezed onto one line and stripped of quotes — git and cargo both emit
# multi-line output with quotes in it, and this is read as JSON.
say() { # state step message [commit]
    local msg
    msg="$(printf '%s' "$3" | tr '\n\r\t' '   ' | tr -d '"\\' | cut -c1-400)"
    printf '{"state":"%s","step":"%s","message":"%s","commit":"%s","started":"%s"}\n' \
        "$1" "$2" "$msg" "${4:-}" "$STARTED" > "$STATE"
    printf '\n=== [%s] %s: %s\n' "$(date '+%H:%M:%S')" "$2" "$3"
}

# Reopening is best-effort in both directions: an update that installed fine
# but couldn't reopen the window is still a successful update, and a failed one
# must still put back the Lantern it closed.
relaunch() {
    # Clear autostart's hidden flag so reopening after an update presents the window.
    unset LANTERN_START_HIDDEN
    if [ "$(uname)" = "Darwin" ]; then
        if [ -w "/Applications" ] && [ -d "/Applications/Lantern.app" ]; then
            open /Applications/Lantern.app >/dev/null 2>&1 || true
        elif [ -d "$HOME/Applications/Lantern.app" ]; then
            open "$HOME/Applications/Lantern.app" >/dev/null 2>&1 || true
        elif [ -d "/Applications/Lantern.app" ]; then
            open /Applications/Lantern.app >/dev/null 2>&1 || true
        fi
    elif [ -x "$HOME/.lantern/bin/lantern-gtk" ]; then
        nohup "$HOME/.lantern/bin/lantern-gtk" </dev/null >/dev/null 2>&1 &
    elif [ -x "$HOME/.lantern/bin/lantern-gui" ]; then
        nohup "$HOME/.lantern/bin/lantern-gui" </dev/null >/dev/null 2>&1 &
    fi
}

fail() {
    say failed "$1" "$2"
    # Only reopen what we closed. Failing before that changed nothing, and
    # launching an app nobody asked for would be its own bug.
    [ "${CLOSED:-0}" = "1" ] && relaunch
    exit 1
}

echo "=================================================================="
echo "Lantern update · $(date) · repo $REPO"
echo "=================================================================="

cd "$REPO" 2>/dev/null || fail start "The source checkout at $REPO is gone.
Set LANTERN_SRC to your clone, e.g.  LANTERN_SRC=~/dev/lantern lantern-update"
command -v git >/dev/null 2>&1 || fail start "git isn't installed."
[ -d "$REPO/.git" ] || fail start "No git checkout at $REPO."

# This script is normally started by the app, detached, with no terminal
# attached to it. A git that decides it needs a credential would block on a
# prompt nobody can see or answer, and the update would sit at "running"
# forever with no error to show. Make every such case fail instead: no
# terminal prompt, ssh in batch mode with a connect timeout, and a stalled
# HTTPS transfer given up on rather than waited out.
export GIT_TERMINAL_PROMPT=0
export SSH_ASKPASS_REQUIRE=never
export GIT_HTTP_LOW_SPEED_LIMIT=1000
export GIT_HTTP_LOW_SPEED_TIME=20
export GIT_SSH_COMMAND="ssh -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=5 -o ServerAliveCountMax=3"

# 1. Refuse to touch a dirty tree ------------------------------------------
if [ -n "$(git status --porcelain 2>/dev/null)" ]; then
    fail start "There are uncommitted changes in $REPO. Lantern won't touch them — commit or stash them first:
$(git status --short | head -10)"
fi

BRANCH="$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo main)"
BEFORE="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"

# Update whatever this branch tracks, not an assumed origin/main — and refuse
# outright on a branch that exists only on this machine, rather than fetching a
# ref that was never pushed.
UPSTREAM="$(git rev-parse --abbrev-ref --symbolic-full-name '@{u}' 2>/dev/null || true)"
if [ -z "$UPSTREAM" ]; then
    fail start "Branch $BRANCH isn't tracking anything on GitHub, so there's nothing to update from. Switch to main and try again."
fi
REMOTE="${UPSTREAM%%/*}"

# 2. Fetch ------------------------------------------------------------------
say running fetch "Fetching $UPSTREAM"
if ! OUT="$(git fetch "$REMOTE" 2>&1)"; then
    fail fetch "Couldn't reach GitHub: $(strip_hints "$OUT")
This is the only step that talks to the internet; the app itself never does."
fi
echo "$OUT"

COUNT="$(git rev-list --count "HEAD..$UPSTREAM" 2>/dev/null || echo 0)"

# The checkout can be current while the installed Lantern is not — someone
# pulled by hand, or this is the machine Lantern is developed on. install.sh
# stamps what it installed; if that is behind HEAD there is still a build to
# do even with nothing to pull. Without this the app's own check said "N new
# commits", the Update button ran this script, and it answered "already up
# to date" and quit.
INSTALLED="$(cat "$DATA/installed-commit" 2>/dev/null || true)"
STALE=0
if [ -n "$INSTALLED" ] && git cat-file -e "$INSTALLED^{commit}" 2>/dev/null; then
    STALE="$(git rev-list --count "$INSTALLED..HEAD" 2>/dev/null || echo 0)"
fi

if [ "$COUNT" = "0" ] && [ "$STALE" != "0" ]; then
    echo "Nothing new to pull, but the installed build ($INSTALLED) is $STALE commit(s) behind this checkout."
    git --no-pager log --oneline --no-decorate "$INSTALLED..HEAD" | sed 's/^/  /'
fi

if [ "$COUNT" = "0" ] && [ "$STALE" = "0" ]; then
    AHEAD="$(git rev-list --count "$UPSTREAM..HEAD" 2>/dev/null || echo 0)"
    if [ "$AHEAD" != "0" ]; then
        echo "You are ahead of $UPSTREAM by $AHEAD commit(s) — nothing to pull."
        echo "(Push with: git -C $REPO push)"
    fi
    say ok done "Already up to date at $BEFORE" "$BEFORE"
    exit 0
fi

if [ "$COUNT" != "0" ]; then
    echo
    bold "$COUNT new commit(s):"
    git --no-pager log --oneline --no-decorate "HEAD..$UPSTREAM" | sed 's/^/  /'
    echo
fi

if [ "$MODE" = "check" ]; then
    echo "--check given, stopping here. Run without it to install."
    exit 0
fi

# 3. Get out of the app's way (handoff only) --------------------------------
# In terminal mode nothing is killed: installs are copy-then-rename, so a
# running Lantern keeps working on its old inode until someone restarts it.
if [ "$MODE" = "handoff" ]; then
    say running wait "Waiting for Lantern to quit"
    lantern_running() {
        pgrep -f 'lantern-gui' >/dev/null 2>&1 \
            || pgrep -f 'lantern-gtk' >/dev/null 2>&1 \
            || pgrep -f 'Lantern\.app/Contents/MacOS/Lantern' >/dev/null 2>&1
    }
    for _ in 1 2 3 4 5; do
        lantern_running || break
        sleep 1
    done
    pkill -f 'lantern-gui' >/dev/null 2>&1 || true
    pkill -f 'lantern-gtk' >/dev/null 2>&1 || true
    pkill -f 'Lantern\.app/Contents/MacOS/Lantern' >/dev/null 2>&1 || true
    CLOSED=1
    for _ in 1 2 3 4; do
        lantern_running || break
        sleep 0.5
    done
fi

# 4. Fast-forward and build -------------------------------------------------
if [ "$COUNT" != "0" ]; then
    say running merge "Fast-forwarding to $UPSTREAM"
    if ! OUT="$(git merge --ff-only "$UPSTREAM" 2>&1)"; then
        fail merge "This checkout has commits GitHub doesn't have, so there's nothing to fast-forward to. Push or reset them first: git -C $REPO status"
    fi
    echo "$OUT"
fi
AFTER="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"

say running build "Building $AFTER (this takes a few minutes)"
bash "$REPO/install.sh"
RC=$?
if [ "$RC" = "3" ]; then
    # install.sh's "the native app can't be built here any more" — shown in
    # the app's update dialog, so it has to carry the fix, not just the fact.
    fail build "GTK 4's development files are missing (an Ubuntu upgrade usually removes them), so the native app can't be rebuilt. Run: sudo apt install libgtk-4-dev — then update again. Nothing was replaced."
elif [ "$RC" != "0" ]; then
    fail build "The build failed. Nothing was replaced — the log above says where it stopped. Your previous Lantern still works."
fi

# 5. Finish -----------------------------------------------------------------
# Record success before relaunching so the reopened app never races ahead of
# update.state and misses the completion notice (reopening itself is best-effort).
say ok done "Updated to $AFTER" "$AFTER"
if [ "$MODE" = "handoff" ]; then
    printf '\n=== [%s] relaunch: Reopening Lantern (%s)\n' "$(date '+%H:%M:%S')" "$AFTER"
    relaunch
elif pgrep -f 'lantern-gtk' >/dev/null 2>&1 || pgrep -f 'lantern-gui' >/dev/null 2>&1; then
    bold "Lantern is running — quit and reopen it to use the new build."
fi

echo "Now at $AFTER."
