#!/bin/sh
# Runs the hooks and commands of plugins on the computer that they are on, which needs only
# apollo-core for it. A client runs the jobs below there with `machine.exec`, and `follow` in a
# terminal of core. `follow` is the only one that runs hooks, whatever clients there are.
#
# Usage: hooks.sh JOB [ARGUMENT]...
#
# Clients of several versions can use one computer at the same time. So what is in the folder
# `apollo.hooks` and in the documents `apollo.hooks` and `apollo.hooks.told`, and what a table of
# hooks looks like, stays as it is or gets another name. Every change here needs a new number.
VERSION=3

job=$1
shift
text=$APOLLO_SCRIPT
unset APOLLO_SCRIPT
# One that is not a whole path does not count, as XDG says.
case ${XDG_STATE_HOME:-} in /*) state=$XDG_STATE_HOME ;; *) state=$HOME/.local/state ;; esac
base=$state/apollo.hooks
here=$base/sessions/${APC_SESSION:-default}
runs=$here/runs
# A file for each run that goes on, with its number as the name: from the moment when somebody has the
# number until the end.
going=$here/going
# A link for each hook that began, to the number of its run: so none begins twice.
marks=$here/once
# The hooks of each client, as `Table` writes them.
tables=$here/tables
tab=$(printf '\t')
newline='
'
mask=$(umask)
# Core puts itself there on other machines, and not every PATH has that folder. Another program can
# be called `apc`, so that name is the last, and it has to say who it is.
PATH=$PATH:$HOME/.local/bin
core=apollo-core
if ! command -v apollo-core >/dev/null; then
    case $(apc --version 2>/dev/null </dev/null) in 'apollo-core '*) core=apc ;; esac
fi
# Most commands at once, and how many of each plugin stay in the log.
MOST=32
KEPT=200
# Every so many runs the old ones go.
TIDY=16
# This much of the output stays, and one byte more that says that there was more.
OUTPUT=65537
# So long after core began, in milliseconds, a program from before can still be one that a stop ends.
ENDING=10000

fail() {
    echo "$1" >&2
    exit 1
}

# What this removes and prints is a list of lines, and it changes folders.
case $here in *"$newline"* | [!/]*) fail "this folder can not have the states of programs: $state" ;; esac

pause() {
    sleep 0.1 2>/dev/null || sleep 1
}

# The version of the newest script that a client put here.
newest() {
    # shellcheck disable=SC2010 # Only numbers.
    ls "$base" 2>/dev/null | sed -n 's/^hooks-\([0-9][0-9]*\)\.sh$/\1/p' | sort -rn | head -n 1
}

# Puts this file where `follow` finds it, unless a newer one is there, and a program for plugins
# that look for Apollo.
settle() {
    [ -n "$text" ] || return 0
    now=$(newest)
    [ "${now:-0}" -lt "$VERSION" ] || return 0
    # Another client that leaves can remove the folder at this moment, so it is made again.
    tries=1
    until why=$(
        exec 2>&1
        umask 077
        mkdir -p "$base" && printf '%s\n' "$text" >"$base/new.$$" &&
            mv -f "$base/new.$$" "$base/hooks-$VERSION.sh" &&
            printf '%s\n' '#!/bin/sh' \
                "echo 'apollo is not on this computer: plugins here use apc' >&2" \
                'exit 127' >"$base/new.$$" && chmod 700 "$base/new.$$" &&
            mv -f "$base/new.$$" "$base/apollo"
    ); do
        [ "$tries" -lt 10 ] || fail "cannot write to $base: $why"
        tries=$((tries + 1))
        pause
    done
    for old in "$base"/hooks-*.sh; do
        number=${old##*/hooks-}
        [ "${number%.sh}" -ge "$VERSION" ] 2>/dev/null || rm -f "$old"
    done
}

# When a process began. The text must be the same whoever asks.
started() {
    if [ -r "/proc/$1/stat" ]; then
        sed 's/.*) //' "/proc/$1/stat" 2>/dev/null | cut -d ' ' -f 20
    else
        LC_ALL=C TZ=UTC0 ps -o lstart= -p "$1" 2>/dev/null | sed 's/ *$//'
    fi
}

# Whether the run in this folder goes on.
goes_on() {
    [ ! -e "$1/code" ] || return 1
    if [ -s "$1/pid" ]; then
        { read -r pid && read -r when; } <"$1/pid"
        kill -0 "$pid" 2>/dev/null && [ "$(started "$pid")" = "$when" ]
        return
    fi
    # It is just starting, for a minute at most, and may have no folder yet.
    at=$1
    [ -d "$1" ] || at=${1%/runs/*}/going/${1##*/}
    [ -n "$(find "$at" -prune -mmin -1 2>/dev/null)" ]
}

# The numbers of the runs, the last first.
numbers() {
    # shellcheck disable=SC2010 # Only numbers.
    ls "$runs" 2>/dev/null | grep '^[0-9][0-9]*$' | sort -rn
}

# Makes the folder of the next number, which nobody else gets.
take_number() {
    read -r number 2>/dev/null <"$runs/.next" || number=
    case $number in '' | *[!0-9]*) number=$(($(numbers | head -n 1) + 1)) ;; esac
    tries=0
    while :; do
        # The shell makes this file only when it is not there. Some versions of `mkdir` say to two
        # that they made the folder.
        if (set -C && : >"$going/$number") 2>/dev/null; then
            [ -e "$runs/$number" ] || break
            rm -f "$going/$number"
        elif [ ! -e "$going/$number" ] && [ ! -e "$runs/$number" ]; then
            # Somebody had it and gave it back, or nobody can write there.
            tries=$((tries + 1))
            [ "$tries" -lt 20 ] || fail "cannot write to $going"
        fi
        number=$((number + 1))
    done
    mkdir "$runs/$number" || { rm -f "$going/$number" && fail "cannot write to $runs"; }
    echo $((number + 1)) >"$runs/.next"
}

# Forgets what ran more than 30 days ago, in every session, all but the last runs of each plugin here,
# and marks whose run is gone.
forget() {
    (
        cd "$base/sessions" || exit
        find . -mindepth 3 -maxdepth 3 -path './*/runs/[0-9]*' -mtime +30 2>/dev/null |
            while IFS= read -r old; do goes_on "$old" || rm -rf "${old:?}"; done
    )
    for number in $(numbers); do
        read -r its 2>/dev/null <"$runs/$number/plugin" && echo "$number $its"
    done | awk -v kept="$KEPT" '++SAME[$2] > kept { print $1 }' |
        while read -r number; do goes_on "$runs/$number" || rm -rf "${runs:?}/$number"; done
    find "$marks" -mindepth 1 -maxdepth 1 -type l -mmin +60 2>/dev/null |
        # A mark leads to its run. As long as that is there, somebody can ask for it.
        while IFS= read -r old; do [ -e "$old" ] || rm -f "$old"; done
}

# ONCE PLUGIN ROOT CONFIG STATE BIN ABOUT PROGRAM [ARGUMENT]...: starts a command of a plugin. ONCE
# names what it is for: a second start with the same name gives the first one. BIN is the Apollo of
# this computer, if there is one, and ABOUT a line of JSON. Prints `limit` or `started`, the number
# of the run and its time.
start() {
    once=$1 plugin=$2 root=$3 config=$4 own=$5 about=$7
    APOLLO_BIN_PATH=${6:-$base/apollo}
    shift 7
    APOLLO_PLUGIN_ID=$plugin APOLLO_PLUGIN_ROOT=$root APOLLO_PLUGIN_CONFIG_DIR=$config
    APOLLO_PLUGIN_STATE_DIR=$own APOLLO_ENV=1
    began && return
    mkdir -p "$config" "$own" || fail "cannot write to $config"
    umask 077
    mkdir -p "$runs" "$going" "$marks" || fail "cannot write to $here"
    since=$(date +%s)
    take_number
    mine=$number run=$runs/$number link=../runs/$number/started
    echo "$since" >"$run/started"
    printf '%s\n' "$plugin" >"$run/plugin"
    printf '%s\n' "$root" >"$run/root"
    printf '%s\n' "$about" >"$run/new" && mv "$run/new" "$run/about" || fail "cannot write to $run"
    # Those that begin at the same moment see each other by their numbers.
    count=0
    for other in "$going"/*; do
        other=${other##*/}
        [ "$other" -lt "$mine" ] || continue
        if goes_on "$runs/$other"; then count=$((count + 1)); else rm -f "$going/$other"; fi
    done
    if [ "$count" -ge "$MOST" ]; then
        echo limit >"$run/code"
        rm -f "$going/$mine"
        ln -s "$link" "$marks/$once"
        echo "limit $mine $since"
        return
    fi
    # In a shell of its own: for a function `dash` keeps the old output open, and this would wait for
    # the end of the command.
    said=$( (carry "$once" "$run" "$root" "$@") 3>&1 >/dev/null 2>&1 </dev/null &)
    if [ "$said" = begun ]; then
        echo "started $mine $since"
        return
    fi
    # Somebody ended it before the command began, or another one has the mark.
    [ "$(readlink "$marks/$once")" != "$link" ] || rm -f "$marks/$once"
    rm -rf "${run:?}"
    rm -f "$going/$mine"
    began || fail "cannot write to $marks"
}

# Prints the run that has the mark.
began() {
    first=$(readlink "$marks/$once" 2>/dev/null) && [ -n "$first" ] || return
    first=${first%/started}
    first=${first##*/}
    word=started
    [ "$(line "$runs/$first/code")" != limit ] || word=limit
    at=$(line "$runs/$first/started")
    [ "$at" != - ] || at=$(date +%s)
    echo "$word $first $at"
}

# Runs a command to its end and notes what came of it. Says on 3 that it begins.
carry() {
    once=$1 run=$2 root=$3
    shift 3
    # It goes on when the terminal of `follow` closes, and when nobody hears that it begins.
    trap '' HUP PIPE
    me=$(exec sh -c 'echo "$PPID"')
    printf '%s\n%s\n' "$me" "$(started "$me")" >"$run/pid.new" && mv "$run/pid.new" "$run/pid" || return
    # Whoever makes the link is the one that runs it. If this process dies before, somebody else
    # does; if it dies after, the command has begun.
    ln -s "../runs/${run##*/}/started" "$marks/$once" || return
    # In a shell of its own: some keep what they could not write, and write it later to the next file.
    (echo begun >&3) 2>/dev/null
    exec 3>&-
    code=126
    if cd "$root" 2>"$run/err" && mkfifo "$run/out.pipe" "$run/err.pipe" 2>"$run/err"; then
        # Opened by name, one end waits for the other, and for ever when the folder goes in between. So
        # this first opens both for reading and writing.
        exec 4<>"$run/out.pipe" 5<>"$run/err.pipe"
        exec 6<"$run/out.pipe" 7<"$run/err.pipe" 8>"$run/out.pipe" 9>"$run/err.pipe"
        exec 4>&- 5>&-
        rm -f "$run/out.pipe" "$run/err.pipe"
        # In shells of their own, as `dash` keeps the old ends open for a function.
        (exec <&6 6<&- 7<&- 8>&- 9>&- && keep "$run/out") &
        (exec <&7 6<&- 7<&- 8>&- 9>&- && keep "$run/err") &
        (
            umask "$mask"
            trap - PIPE
            case $1 in -*) echo "$1: not found" >&2 && exit 127 ;; esac
            become "$@"
        ) >&8 2>&9 6<&- 7<&- 8>&- 9>&-
        code=$?
        exec 6<&- 7<&- 8>&- 9>&-
        # What it left behind can hold them open. Then this goes on a second after the last output,
        # and after five in any case.
        tries=0 quiet=0 had=
        until [ -e "$run/out.end" ] && [ -e "$run/err.end" ] || [ "$quiet" -ge 10 ] || [ "$tries" -ge 50 ]; do
            pause
            now=$(cat "$run/out" "$run/err" 2>/dev/null | wc -c)
            [ "$now" = "$had" ] || quiet=0
            had=$now tries=$((tries + 1)) quiet=$((quiet + 1))
        done
        if [ "$code" -ne 0 ] && is_too_long "$@"; then
            code=long
            echo 'what this command gets is too long for this system, so it did not run' >"$run/err"
        fi
    fi
    date +%s >"$run/ended"
    # What still comes goes into the old files, which nobody has any more.
    for file in out err; do
        [ -e "$run/$file" ] || : >"$run/$file"
        cat "$run/$file" >"$run/$file.new" && mv "$run/$file.new" "$run/$file"
        rm -f "$run/$file.end"
    done
    echo "$code" >"$run/code.new" && mv "$run/code.new" "$run/code"
    rm -f "$going/${run##*/}"
    # Only now and then, as it looks at every run. Nobody waits for it here.
    [ $((${run##*/} % TIDY)) -ne 0 ] || forget
}

# Runs a program with all that a plugin gets, in place of this shell.
become() {
    # Only here: when they are too long, no program at all starts with them.
    export APOLLO_PLUGIN_ID APOLLO_PLUGIN_ROOT APOLLO_PLUGIN_CONFIG_DIR APOLLO_PLUGIN_STATE_DIR
    export APOLLO_BIN_PATH APOLLO_ENV APOLLO_PLUGIN_EVENT APOLLO_PLUGIN_EVENT_JSON
    export APOLLO_PLUGIN_CONTEXT_JSON APC_TERMINAL_ID APOLLO_WORKSPACE_ID APOLLO_TAB_ID APOLLO_PANE_ID
    # `exec` takes only programs: no function of this script and no word of the shell.
    exec "$@"
}

# Whether this system starts no program at all with so much. The words of a shell for that depend on the
# language, and the code on the shell. So another program gets the same.
is_too_long() {
    (become /bin/sh -c : "$@") >/dev/null 2>&1 </dev/null && return 1
    # Else nothing starts at the moment, for another reason.
    (exec /bin/sh -c :) >/dev/null 2>&1 </dev/null
}

# FILE: keeps the beginning of the input, each byte at once, and lets the rest go.
keep() {
    dd bs=1 count="$OUTPUT" >"$1" 2>/dev/null
    cat >/dev/null
    [ -e "${1%/*}/ended" ] || : >"$1.end"
}

size() {
    [ -e "$1" ] || { echo 0 && return; }
    size=$(($(wc -c <"$1")))
    [ "$size" -le "$OUTPUT" ] || size=$OUTPUT
    echo "$size"
}

line() {
    read -r line 2>/dev/null <"$1" || line=-
    printf '%s\n' "${line:--}"
}

# BEFORE MOST [PLUGIN]: the last runs with a number below BEFORE, the last first. For each a line
# with its number, start, end, code and the sizes of its output, a line about it, and the output.
logs() {
    before=$1 most=$2 plugin=$3
    for number in $(numbers); do
        [ "$most" -gt 0 ] || break
        run=$runs/$number
        [ "$number" -lt "$before" ] && [ -e "$run/about" ] || continue
        [ -z "$plugin" ] || [ "$(line "$run/plugin")" = "$plugin" ] || continue
        most=$((most - 1))
        code=$(line "$run/code")
        if [ "$code" = - ] && ! goes_on "$run"; then
            # It can have ended just now.
            code=$(line "$run/code")
            [ "$code" != - ] || code=lost
        fi
        out=$(size "$run/out") err=$(size "$run/err")
        echo "$number $(line "$run/started") $(line "$run/ended") $code $out $err"
        cat "$run/about"
        [ "$out" -eq 0 ] || head -c "$out" "$run/out"
        [ "$err" -eq 0 ] || head -c "$err" "$run/err"
    done
}

# Prints the folder for states, the folder of the session and the newest script that a client put
# here with its version.
places() {
    now=$(newest)
    # Another client that left has just removed it. The next job puts this one back.
    now=${now:-$VERSION}
    printf '%s\n' "$state" "$base" "$here" "$base/hooks-$now.sh" "$now"
}

# FILE: its text in `its` and the size of that. Read once, since another client can write or remove it
# at any moment.
whole() {
    its=$(cat "$1" 2>/dev/null && echo .) || return
    its=${its%.}
    size=$(($(printf %s "$its" | wc -c)))
}

# The table of each client, also an empty one: its name, the size and the text.
tables() {
    places
    for table in "$tables"/*; do
        whole "$table" || continue
        printf '%s\n%s\n%s' "${table##*/}" "$size" "$its"
    done
}

# CLIENT: forgets its table when nothing is in it, and all that is here when nobody uses it.
leave() {
    [ -s "$tables/$1" ] || rm -f "$tables/$1"
    rmdir "$tables" 2>/dev/null
    is_used && return
    for session in "$base"/sessions/*/; do
        rm -f "$session"/once/* "$session"/going/* "$session"/runs/.next
        rmdir "$session/once" "$session/going" "$session/runs" "$session" 2>/dev/null
    done
    rm -f "$base/apollo" "$base"/hooks-*.sh
    # Another client can have come meanwhile. Its script starts again when it is back.
    if is_used; then settle; fi
    rmdir "$base/sessions" "$base" 2>/dev/null
    return 0
}

is_used() {
    for session in "$base"/sessions/*/; do
        [ ! -d "$session/tables" ] || return 0
        for run in "$session"/runs/[0-9]*; do
            [ ! -d "$run" ] || return 0
        done
    done
    return 1
}

# For each PATH what it leads to, the size and the text of the manifest.
manifests() {
    places
    for path; do
        file=$path
        [ ! -d "$file" ] || file=${file%/}/apollo-plugin.toml
        if [ -f "$file" ] && folder=$(cd -P "$(dirname "$file")" && pwd -P) && whole "$file"; then
            printf '%s\n%s\n%s' "$folder/$(basename "$file")" "$size" "$its"
        else
            printf '%s\n-\n' "$path"
        fi
    done
}

# Reads a line of JSON into V: `V["a|0|b"]` is what `.a[0].b` has, a text with its quotes.
# shellcheck disable=SC2016
JSON='
function here() { return D == 0 ? "" : (P[D] == "" ? "" : P[D] "|") N[D] }
# Keys keep their order for `written`.
function put(v,    h) {
    h = here()
    if (D && !(h in V)) KEYS[P[D], ++COUNT[P[D]]] = N[D]
    V[h] = v
    return h
}
function literal() { if (L != "") { put(L); L = "" } }
function parse(s,    q, n, i, j, m, c, t, k) {
    split("", V); split("", COUNT); D = 0; L = ""; KEY = 0
    n = split(s, q, "\"")
    for (i = 1; i <= n; i++) {
        t = q[i]; m = length(t)
        for (j = 1; j <= m; j++) {
            c = substr(t, j, 1)
            if (c == "{" || c == "[") {
                k = put(c)
                D++; P[D] = k; O[D] = c == "{"; N[D] = 0; KEY = O[D]
            } else if (c == "}" || c == "]") { literal(); D--; KEY = 0
            } else if (c == ",") { literal(); if (O[D]) KEY = 1; else N[D]++
            } else if (c == ":") KEY = 0
            else if (c != " ") L = L c
        }
        if (i == n) break
        t = q[++i]
        while (match(t, /\\+$/) && RLENGTH % 2) t = t "\"" q[++i]
        if (KEY) N[D] = t; else put("\"" t "\"")
    }
}
# The text at this place, without its quotes. It takes the place and not the value: gawk 5.3.2 breaks
# when a function gets an entry that is not there. Elsewhere an empty text behind the entry does it.
function text(at) { return (at in V) && V[at] ~ /^"/ ? substr(V[at], 2, length(V[at]) - 2) : "" }
# What is at this place, as JSON.
function written(at,    v, i, k, list) {
    v = V[at]
    if (v != "{" && v != "[") return v
    for (i = 1; i <= COUNT[at]; i++) {
        k = KEYS[at, i]
        list = list (i > 1 ? "," : "") (v == "{" ? "\"" k "\":" : "") written(at "|" k)
    }
    return v list (v == "{" ? "}" : "]")
}
function answer(s) { parse(s); if (V["result"] != "{") { BAD = 1; exit 1 } }
'

# Finds out what hooks have to hear. A line each: the ids of the hooks that ran since the last time,
# those whose change of the layout is not known yet with the time since when, the event of core or `-`,
# what this script told last or `-`, the last answer about `apollo.hooks` or `-`, and the answers about
# the terminals of now, `apollo.hooks.told`, `apollo.hooks` and the layout. `begins`: 1 when a session
# does so now, `later` when nobody knows yet. `clients` has those with hooks.
#
# A session begins for a client when that comes for the first time. All start hooks of a session have
# the same id for their marks, so a plugin that two clients have starts once. As long as nobody knows
# whether a session begins, `started` is false, and so is `begun` for the clients that wait for it.
#
# Core tells everything in its order, but the terminals of now can be further than the event. So an
# event is only about its own terminal. The snapshot with which the events begin is about all.
#
# It prints what to write to `apollo.hooks.told`, and then the hooks to run. Those that this script
# finds out itself wait there until they ran, so that none is lost with it. What a client noted waits
# in `apollo.hooks`, which only clients write: they remove what is over. When core died, both are gone,
# and what a client noted before that goes on among what this script found out itself.
# shellcheck disable=SC2016
LOOK='
# What the layout says about a pane, or else a tab or a workspace. Sets TAB and TERMINAL.
function about(ws, tab, pane,    at, w, t, more) {
    TAB = tab; TERMINAL = ""
    for (at in V) {
        if (pane != "" && V[at] == "{" && at ~ /\|panes\|[^|]*$/ && substr(at, length(at) - length(pane)) == "|" pane) {
            t = at; sub(/\|panes\|.*/, "", t); TAB = text(t "|id"); TERMINAL = text(at "|terminal")
        } else if (pane == "" && tab != "" && V[at] == "\"" tab "\"" && at ~ /\|tabs\|[0-9]+\|id$/) { t = at; sub(/\|id$/, "", t)
        } else if (V[at] == "\"" ws "\"" && at ~ /\|workspaces\|[0-9]+\|id$/) { w = at; sub(/\|id$/, "", w) }
    }
    if (ws != "") more = more ",\"workspace_id\":\"" ws "\""
    if (SPACE == "" && V[w "|name"] ~ /^"/) SPACE = V[w "|name"]
    if (SPACE != "") more = more ",\"workspace_label\":" SPACE
    if (CWD != "" || w != "") more = more ",\"workspace_cwd\":" (CWD != "" ? CWD : V[w "|cwd"])
    if (TAB != "") more = more ",\"tab_id\":\"" TAB "\""
    if (t != "") more = more ",\"tab_label\":" (V[t "|name"] ~ /^"/ ? V[t "|name"] : "\"" substr(t, match(t, /[0-9]+$/)) + 1 "\"")
    if (pane != "") more = more ",\"focused_pane_id\":\"" pane "\""
    return more
}
function agent_status(word, turn, seen, was) {
    if (word == "working" || word == "blocked") return word
    if (word == "error") return "blocked"
    if (seen == "" && (was == "working" || was == "blocked") && turn > 0) { UNSEEN = turn - 1; return "done" }
    return seen != "" && turn > seen + 0 ? "done" : "idle"
}
# Notes something that this script found out.
function tell(name, a, data,    pane, ws, more, k, id) {
    # Nobody told anything yet: this is how it begins, and no news.
    if (FIRST && name != "pane.exited") return
    pane = PANE[a]; ws = pane; sub(/:.*/, "", ws)
    more = about(ws, "", pane)
    if (CWD != "") more = more ",\"focused_pane_cwd\":" CWD
    if (AGENT != "") more = more ",\"focused_pane_agent\":\"" AGENT "\",\"focused_pane_status\":\"" STATUS "\""
    k = name; sub(/\./, "_", k)
    id = sprintf("%013.0f-%06d-script", now, ++COUNTED)
    IDS[++TOLD] = id
    EVENT[id] = "{\"event\":\"" k "\",\"data\":{\"type\":\"" k "\",\"pane_id\":\"" pane "\",\"workspace_id\":\"" ws "\"" data "}}"
    CONTEXT[id] = "{" substr(more, 2) ",\"invocation_source\":\"api\",\"correlation_id\":\"" name "\"}"
    NAME[id] = name; WS[id] = ws; IN[id] = TAB; ON[id] = pane; AT[id] = a
    OWN[id] = 1
}
function field(at, what,    v) {
    v = text(at "|" what "_id")
    if (v == "") v = text(at "|workspace|" what "_id")
    if (v == "") v = text(at "|tab|" what "_id")
    if (v == "") v = text(at "|pane|" what "_id")
    return v
}
# Keeps what is in a list of events that wait. The last word about one counts.
function waiting(all, own,    i, id, at, data) {
    for (i = 1; i <= COUNT[all]; i++) {
        id = KEYS[all, i]; at = all "|" id
        if (own && id in OVER) continue
        if (!(id in LAYOUT)) IDS[++TOLD] = id
        LAYOUT[id] = V[at "|layout"] + 0
        if (own) OWN[id] = 1; else { NOTED[id] = 1; delete OWN[id] }
        AT[id] = text(at "|terminal")
        CLIENT[id] = text(at "|client")
        if (V[at "|event"] != "{") continue
        NAME[id] = text(at "|event|event"); sub(/_/, ".", NAME[id]); EVENT[id] = written(at "|event")
        if (V[at "|context"] == "{") {
            CONTEXT[id] = written(at "|context"); data = at "|context"
            WS[id] = text(data "|workspace_id"); IN[id] = text(data "|tab_id"); ON[id] = text(data "|focused_pane_id")
        } else {
            data = at "|event|data"
            WS[id] = field(data, "workspace"); IN[id] = field(data, "tab"); ON[id] = field(data, "pane")
            if (WS[id] == "") WS[id] = text(data "|workspace_ids|0")
        }
    }
}
# Keeps what is asked of each terminal.
function keep(prefix,    i, a, at) {
    for (i = 0; (at = prefix "|" i) in V; i++) {
        a = text(at "|address")
        if (index(a, "/")) continue
        PANE[a] = V[at "|labels|apollo.detached"] ~ /1/ || V[at "|labels|tui.popup"] != "" ? "" : text(at "|labels|apollo.pane")
        SPACES[a] = V[at "|labels|apollo.space-name"]
        FOLDER[a] = V[at "|foreground|cwd"] ~ /^"/ ? V[at "|foreground|cwd"] : V[at "|cwd"]
        if (V[at "|state"] == "\"finished\"") { ENDED[a] = text(at "|reason"); continue }
        LIVE[a]
        SEEN[a] = text(at "|labels|apollo.seen")
        TURN[a] = V[at "|turn"] + 0
        WORD[a] = text(at "|status|state"); APP[a] = text(at "|status|app")
    }
}
function exited(a, pane) {
    PANE[a] = pane; CWD = FOLDER[a]; SPACE = SPACES[a]; AGENT = ""
    tell("pane.exited", a, "")
}
function or_none(v) { return v == "" ? "-" : v }
NR == 1 { n = split($0, K, " "); for (i = 1; i <= n; i++) RAN[K[i]] = 1; next }
NR == 2 { n = split($0, K, " "); for (i = 1; i <= n; i++) { split(K[i], pair, "="); SINCE[pair[1]] = pair[2] } ; next }
NR == 3 {
    parse($0)
    k = V["terminals"] == "[" ? "terminals" : "params|terminals"
    if (V[k] == "[") { ALL = 1; keep(k) }
    else if (V["params|type"] ~ /"(status|finished|labels)"/) {
        T = text("params|terminal"); TYPE = text("params|type")
        SAID = text("params|data|status|state"); SAID_APP = text("params|data|status|app")
        WHY = text("params|data|reason")
    }
    next
}
NR == 4 { LAST = $0; next }
NR == 5 { NOTES = $0; next }
NR == 6 { answer($0); if (!ALL) keep("result|terminals"); next }
NR == 7 {
    answer($0)
    version = V["result|version"] + 0; now = V["result|now_ms"] + 0
    STARTED = V["result|value|started"] == "true"; UNSURE = V["result|value|started"] == "false"
    # Core forgets the document when it dies. This script still has it, when it lived on.
    FORGOT = V["result|value"] != "{"
    if (LAST == "-") CHANGED = 1
    else if (FORGOT) { parse("{\"result\":{\"value\":" LAST "}}"); CHANGED = 1 }
    FIRST = V["result|value|agents"] != "{"
    for (at in V) {
        n = split(at, K, "|")
        if (n == 5 && K[3] == "agents") { ENTRY[K[4]] = 1; HEARD[K[4], K[5]] = text(at) }
        else if (n == 4 && K[3] == "panes") WAS[K[4]] = text(at)
        else if (n == 4 && K[3] == "over") OVER[text(at)] = 1
        else if (n == 4 && K[3] == "begun") BEGUN[K[4]] = V[at]
    }
    SESSION = text("result|value|session")
    waiting("result|value|waiting", 1)
    count = split(clients, HERE, " ")
    if (!STARTED && !UNSURE) {
        CHANGED = 1; SESSION = sprintf("%013.0f-000000-script", now)
        if (begins == 1) split("", BEGUN)
        else for (i = 1; i <= count; i++) if (begins != "later") BEGUN[HERE[i]] = "true"
            else if (!(HERE[i] in BEGUN)) BEGUN[HERE[i]] = "false"
    } else if (!STARTED && begins != "later") {
        CHANGED = 1
        # Those that came meanwhile had their beginning.
        for (k in BEGUN) if (begins != 1) BEGUN[k] = "true"; else if (BEGUN[k] == "false") delete BEGUN[k]
    }
    if (FORGOT && NOTES != "-") { answer(NOTES); waiting("result|value|waiting", 1) }
    next
}
NR == 8 {
    answer($0)
    waiting("result|value|waiting", 0)
    for (i = 1; i <= count; i++) if (!(HERE[i] in BEGUN)) {
        BEGUN[HERE[i]] = "true"; CHANGED = 1
        # A client that was here before its hooks came noted that.
        if (V["result|value|began|" HERE[i]] == "true") continue
        id = sprintf("%013.0f-%06d-script", now, ++COUNTED)
        IDS[++TOLD] = id; OWN[id] = 1; CLIENT[id] = HERE[i]
    }
    for (at in V) if (split(at, K, "|") == 4 && K[3] == "shown") SHOW[K[4]] = written(at)
    next
}
{ answer($0) }
END {
    if (BAD) exit 1
    if (NR != 9) exit 1
    if (TYPE == "status" && T in LIVE) { WORD[T] = SAID; if (SAID_APP != "") APP[T] = SAID_APP }
    for (a in ENTRY) if (!(a in LIVE)) { delete ENTRY[a]; CHANGED = 1 }
    for (a in LIVE) if (PANE[a] != "" && (ALL || a == T)) {
        was = HEARD[a, "status"]; had = HEARD[a, "agent"]
        # Its turn goes on until its status says something else.
        if (TYPE == "labels" && (was == "working" || was == "blocked")) continue
        CWD = FOLDER[a]; SPACE = SPACES[a]; AGENT = STATUS = UNSEEN = ""
        if (WORD[a] == "") {
            # An agent that never told anything is known to clients only.
            if (!(a in ENTRY)) continue
            tell("pane.agent_detected", a, ",\"released\":true")
            delete ENTRY[a]; CHANGED = 1
            continue
        }
        AGENT = APP[a] != "" ? APP[a] : had
        STATUS = agent_status(WORD[a], TURN[a], SEEN[a], was)
        if (AGENT == "" || ((a in ENTRY) && AGENT == had && STATUS == was)) continue
        if (UNSEEN != "") LABELS = LABELS "label\t" a "\tapollo.seen=" UNSEEN "\n"
        if (AGENT != had) tell("pane.agent_detected", a, ",\"agent\":\"" AGENT "\"")
        # A client notes how it shows an agent, such as a title.
        more = a in SHOW && length(SHOW[a]) > 2 ? "," substr(SHOW[a], 2, length(SHOW[a]) - 2) : ""
        if (STATUS != was) tell("pane.agent_status_changed", a, ",\"agent_status\":\"" STATUS "\",\"agent\":\"" AGENT "\"" more)
        ENTRY[a] = 1; HEARD[a, "agent"] = AGENT; HEARD[a, "status"] = STATUS
        CHANGED = 1
    }
    if (ALL) {
        # Those that ended while nobody listened. What ended before anybody did is no news.
        for (a in WAS) if (!(a in LIVE)) {
            if (WAS[a] != "" && ENDED[a] == "exited") exited(a, WAS[a])
            delete WAS[a]; CHANGED = 1
        }
    } else if (TYPE == "finished" && !(T in WAS && WAS[T] == "")) {
        k = WAS[T] != "" ? WAS[T] : PANE[T]
        # It ended before it was seen with its pane.
        if (k == "") for (at in V) if (at ~ /\|panes\|[^|]*\|terminal$/ && text(at) == T) {
            k = at; sub(/\|terminal$/, "", k); sub(/.*\|/, "", k)
        }
        if (WHY == "exited" && k != "") exited(T, k)
        # Told, also when the answer of core about it is lost.
        WAS[T] = ""; CHANGED = 1
    }
    for (a in WAS) if (a != T && WAS[a] == "") delete WAS[a]
    # Core can have forgotten a terminal when it tells its end, and then nobody else knows its pane.
    for (a in LIVE) if (PANE[a] != "" && WAS[a] != PANE[a]) { WAS[a] = PANE[a]; CHANGED = 1 }
        else if (PANE[a] == "" && a in WAS) { delete WAS[a]; CHANGED = 1 }

    for (id in RAN) if (NOTED[id] && !(id in OVER)) { OVER[id] = 1; CHANGED = 1 }
    for (id in OVER) if (NOTED[id]) over = over (over == "" ? "" : ",") "\"" id "\""; else CHANGED = 1
    for (i = 1; i <= TOLD; i++) {
        id = IDS[i]
        if (OWN[id]) {
            if (id in RAN) { CHANGED = 1; continue }
            own = own (own == "" ? "" : ",") "\"" id "\":{"
            if (id in EVENT) own = own "\"terminal\":\"" AT[id] "\",\"event\":" EVENT[id] (id in CONTEXT ? ",\"context\":" CONTEXT[id] : "") (LAYOUT[id] ? ",\"layout\":" LAYOUT[id] : "")
            else own = own "\"client\":\"" CLIENT[id] "\""
            own = own "}"
        } else if (id in OVER) continue
        # A client says so when its change is written. When it died before that, or the line to it is
        # cut, the version of the layout has to do. Clocks of computers differ, so what counts is how
        # long this was seen.
        if (LAYOUT[id]) {
            if (!(id in SINCE)) SINCE[id] = now
            if (now - SINCE[id] < 10000) { left = left (left == "" ? "" : " ") id "=" sprintf("%.0f", SINCE[id]); continue }
            # Without its change of the layout, nothing happened.
            if (LAYOUT[id] > V["result|version"] + 0) { HOOKS = HOOKS "over\t" id "\n"; continue }
        }
        if (!(id in EVENT)) {
            HOOKS = HOOKS "start\t" id "\t" SESSION "\t" CLIENT[id] "\n"
            continue
        }
        SPACE = CWD = ""
        more = about(WS[id] "", IN[id] "", ON[id] "")
        if (!(id in CONTEXT)) CONTEXT[id] = "{" substr(more, 2) (more == "" ? "" : ",") "\"invocation_source\":\"api\",\"correlation_id\":\"" NAME[id] "\"}"
        HOOKS = HOOKS "hook\t" id "\t" NAME[id] "\t" or_none(AT[id] != "" ? AT[id] : TERMINAL) "\t" or_none(WS[id] "") "\t" or_none(TAB) "\t" or_none(ON[id] "") "\t" EVENT[id] "\t" CONTEXT[id] "\n"
    }
    if (CHANGED) {
        for (a in ENTRY) agents = agents (agents == "" ? "" : ",") "\"" a "\":{\"agent\":\"" HEARD[a, "agent"] "\",\"status\":\"" HEARD[a, "status"] "\"}"
        for (a in WAS) panes = panes (panes == "" ? "" : ",") "\"" a "\":\"" WAS[a] "\""
        for (k in BEGUN) begun = begun (begun == "" ? "" : ",") "\"" k "\":" BEGUN[k]
        print "set\t" version "\t{\"started\":" (begins == "later" ? "false" : "true") ",\"session\":\"" SESSION "\",\"begun\":{" begun "},\"agents\":{" agents "},\"panes\":{" panes "},\"waiting\":{" own "},\"over\":[" over "]}"
    }
    printf "waits\t%s\n%s%s", left, LABELS, HOOKS
}
'

ask() {
    printf '{"jsonrpc":"2.0","id":1,"method":"%s","params":%s}\n' "$1" "$2"
}

# Whether a session begins: no terminal has a program that ran before this core did. It is no beginning
# when core restarts or crashed and a program lived on, be it only this script. 2: core doesn't say. 3:
# nobody knows yet, as core just began: it can have died while it stopped, and then the last programs
# still end. `unsure` is 1 when that is what this said before.
begins() {
    # The time first: with it after, core would look younger than it is.
    facts=$({
        ask doc.get '{"name":"apollo.clock"}'
        ask server.status '{}'
        ask terminal.list '{}'
    } | "$core" connect) || return 2
    # Linux knows only the second in which it started, so a program can seem that much older.
    step=0
    [ ! -r /proc/self/stat ] || step=1000
    # shellcheck disable=SC2016
    old=$(printf '%s\n' "$facts" | awk -v ending="$ENDING" "$JSON"'
        { answer($0) }
        NR == 1 { now = V["result|now_ms"] }
        NR == 2 {
            start = now - V["result|uptime_ms"]
            printf "%.0f %d\n", start, (V["result|uptime_ms"] + 0 < ending)
        }
        NR == 3 {
            for (i = 0; (at = "result|terminals|" i) in V; i++)
                if (V[at "|pid"] ~ /^[0-9]/ && V[at "|address"] !~ /\// && V[at "|created_ms"] + 0 < start)
                    print text(at "|address"), V[at "|pid"]
        }') || return 2
    read -r start young <<END
$old
END
    # shellcheck disable=SC2016
    old=$(printf '%s\n' "$old" | sed 1d | while read -r id pid; do
        ask terminal.processes "{\"terminal\":\"$id\"}" | "$core" connect |
            awk -v id="$id" -v pid="$pid" -v step="$step" -v start="$start" "$JSON"'{
                answer($0)
                for (i = 0; (at = "result|processes|" i) in V; i++)
                    if (V[at "|pid"] == pid && V[at "|started_ms"] + step < start + 0) print id
            }'
    done)
    # By now a person can have ended the last one.
    [ "$young" = 1 ] || [ "$unsure" = 0 ] || return 1
    [ -n "$old" ] || return 0
    # This script lived on, so nothing was stopped.
    case $newline$old$newline in *"$newline${APC_TERMINAL_ID:--}$newline"*) return 1 ;; esac
    [ "$young" = 0 ] || return 3
    return 1
}

# Looks after EVENT, one of core or `-`, and runs the hooks that have to hear of anything. It ends when
# there is nothing more. Fails when it has to be done again: every hook has its mark, so nothing runs
# twice then.
hear() {
    ran=
    while :; do
        case $event in *'"type":"finished"'*) which='{"all":true}' ;; *) which='{}' ;; esac
        answers=$({
            ask terminal.list "$which"
            ask doc.get '{"name":"apollo.hooks.told"}'
            ask doc.get '{"name":"apollo.hooks"}'
            ask doc.get '{"name":"apollo.layout"}'
        } | "$core" connect) || return
        begins=0 unsure=''
        case $(printf '%s\n' "$answers" | sed -n 2p) in
        *'"started":true'*) ;;
        *'"started":false'*) unsure=1 ;;
        *) unsure=0 ;;
        esac
        if [ -n "$unsure" ]; then
            begins
            case $? in 0) begins=1 ;; 2) return 1 ;; 3) begins=later ;; esac
        fi
        clients=
        for table in "$tables"/*; do [ ! -s "$table" ] || clients="$clients ${table##*/}"; done
        found=$(printf '%s\n' "$ran" "$waits" "$event" "$last" "$noted" "$answers" |
            awk -v begins="$begins" -v clients="$clients" "$JSON$LOOK") || return
        write=$(printf '%s\n' "$found" | sed -n "s/^set$tab//p")
        [ -z "$write" ] || last=${write#*"$tab"}
        noted=$(printf '%s\n' "$answers" | sed -n 3p)
        if [ -n "$write" ]; then
            printf '{"jsonrpc":"2.0","id":1,"method":"doc.set","params":%s,"version":%s,"value":%s}}\n' \
                '{"name":"apollo.hooks.told","ephemeral":true' "${write%%"$tab"*}" "$last" |
                "$core" connect | grep -q '"result"' || return
        fi
        event=- ran=
        while IFS=$tab read -r what a b c d e f g h; do
            case $what in
            waits) waits=$a ;;
            label) "$core" label "$a" "$b" >/dev/null 2>&1 ;;
            over) ran="$ran $a" ;;
            start | hook)
                once=$a
                if [ "$what" = start ]; then
                    once=$b client=$c c=- d=- e=- f=- g=- b=startup
                    h='{"invocation_source":"startup","correlation_id":"plugin.startup"}'
                else client=; fi
                # Those that began have their marks, so only the others are started again.
                tries=0
                until tell "$once" "$b" "$c" "$d" "$e" "$f" "$g" "$h" "$client"; do
                    tries=$((tries + 1))
                    [ "$tries" -lt 10 ] || break
                    pause
                done
                ran="$ran $a"
                ;;
            esac
        done <<END
$found
END
        [ -n "$ran" ] || return 0
    done
}

# The tables that are there, the newest first.
newest_tables() {
    for table in "$tables"/*; do
        [ -s "$table" ] && read -r _ at <"$table" && printf '%s %s\n' "$at" "$table"
    done | sort -rn | cut -d ' ' -f 2-
}

# Runs every table. Each hook in it calls `hook`. When two clients have a plugin, that of the newest
# table counts.
each_hook() {
    seen=' '
    while read -r table; do
        # What comes next in a table is no news for that one.
        mine=
        # shellcheck disable=SC1090 # A client writes it.
        [ -z "$table" ] || . "$table"
        seen=$seen$mine
    done <<END
$(newest_tables)
END
}

# ID: whether this plugin was in no newer table.
is_mine() {
    case $seen in *" $1 "*) return 1 ;; esac
    mine="$mine$1 "
}

# ID EVENT TERMINAL WORKSPACE TAB PANE JSON CONTEXT [CLIENT]: runs the hooks for an event, all or those
# of one client. Fails when one did not start.
tell() {
    (
        # What there is none of is not there: this has the variables of its own terminal.
        unset APC_TERMINAL_ID APOLLO_WORKSPACE_ID APOLLO_TAB_ID APOLLO_PANE_ID APOLLO_PLUGIN_EVENT_JSON
        unset APOLLO_PLUGIN_EVENT APOLLO_PLUGIN_CONTEXT_JSON
        told=$1 only=$9 APOLLO_PLUGIN_EVENT=$2 APOLLO_PLUGIN_CONTEXT_JSON=$8
        [ "$3" = - ] || APC_TERMINAL_ID=$3
        [ "$4" = - ] || APOLLO_WORKSPACE_ID=$4
        [ "$5" = - ] || APOLLO_TAB_ID=$5
        [ "$6" = - ] || APOLLO_PANE_ID=$6
        [ "$7" = - ] || APOLLO_PLUGIN_EVENT_JSON=$7
        # EVENT ID NAME ROOT CONFIG STATE BIN ABOUT PROGRAM [ARGUMENT]...
        hook() {
            # A plugin whose folder is away, as with its disk, hears nothing until it is there again.
            is_mine "$2" && [ "$1" = "$APOLLO_PLUGIN_EVENT" ] && [ -d "$4" ] || return 0
            [ -z "$only" ] || [ "${table##*/}" = "$only" ] || return 0
            of=$2 name=$3
            shift 3
            # One that can't start ends only its own shell.
            (start "$told-$name" "$of" "$@") || failed=1
        }
        failed=
        each_hook
        [ -z "$failed" ]
    ) >/dev/null
}

# Runs the hooks until somebody ends its terminal: the client that takes the last hook away, or a
# person.
follow() {
    waits='' last=- noted=- begins=0
    while :; do
        "$core" events
        # The program that holds the terminal is gone, and nobody ended this.
        kill -0 "$PPID" 2>/dev/null || exit
        sleep 1
    done | while read -r event; do
        case $event in
        # Every 15 seconds. Nobody tells when a client died in the middle.
        *'"method":"heartbeat"'*) if [ -n "$waits" ]; then event=-; else continue; fi ;;
        *'"type":"status"'* | *'"type":"finished"'* | *'"type":"labels"'* | *'"type":"created"'*) ;;
        *'"seq"'*'"terminals"'*) ;;
        # It can be the last one from before core began. A terminal that is kept does not finish then.
        *'"type":"lost"'*) [ "$begins" = later ] || continue ;;
        # The documents of other computers are in this stream too.
        *'"type":"doc"'*'"machine":"'* | *'"machine":"'*'"type":"doc"'*) continue ;;
        *'"name":"apollo.hooks"'*) event=- ;;
        *) continue ;;
        esac
        failed=0
        until hear; do
            failed=$((failed + 1))
            # Core starts this again, with a new snapshot.
            [ "$failed" -lt 20 ] || { kill "$$" && exit; }
            sleep 1
        done
    done
}

settle
case $job in
start | logs | tables | leave | manifests | follow) "$job" "$@" ;;
*) fail "no job $job" ;;
esac
