#!/usr/bin/env bash
# Shuts a Linux with systemd down for real, starts it again, and checks that every kept terminal is back
# at its place with a shell, and that no closed one is. Three ways:
#   linger  power off; the user's manager runs without a login
#   login   power off; the manager runs as long as a login, which takes 12 s to end, and core only then
#   exit    only the user's manager ends, and core 12 s after the rest
#   scripts/shutdown-test.sh <apollo-core>
# On Linux, with docker and jq. The machine that is shut down is a privileged container of this script's.
set -euo pipefail
bin=$(realpath "$1") box=apc-shutdown-$$ bad=0
apc=/home/tester/.local/bin/apc
trap 'docker rm -f "$box" > /dev/null 2>&1; docker rmi -f "$box" > /dev/null 2>&1' EXIT
docker build -q -t "$box" - << 'END'
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends \
      dbus dbus-user-session libpam-systemd login systemd systemd-sysv zsh \
 && useradd --uid 1500 --create-home --shell /bin/bash tester && touch /home/tester/.zshrc
CMD ["/sbin/init"]
END

root() { docker exec "$box" "$@"; }
user() { docker exec -u tester -w /home/tester -e HOME=/home/tester -e XDG_RUNTIME_DIR=/run/user/1500 "$box" "$@"; }
soon() { # <seconds> <what> <command>
  local until=$((SECONDS + $1)) what=$2
  shift 2
  until "$@"; do
    [ "$SECONDS" -lt "$until" ] || { echo "$way: waited too long for $what"; show; exit 1; }
    sleep 0.2
  done
}
each() { # <jq program>, on the whole record of every terminal
  local t
  for t in $(user "$apc" --json ls --all | jq -r '.terminals[].address' | sort); do user "$apc" --json get "$t" | jq -c "$1"; done
}
show() {
  each '[.address, .name, .state, .reason, .exit_code, .pid, .argv]' || :
  user sh -c 'cat ~/.local/state/apollo-core/*/core.log' || root journalctl --no-pager -n 50 || :
}
wrong() { echo "$way: WRONG: $*"; bad=1; }
is() { user "$apc" --json get "$1" | jq -e "$2" > /dev/null; }

up() { case $(root systemctl is-system-running 2> /dev/null) in running | degraded) ;; *) return 1 ;; esac; }
# Ends 12 s after everything else was told to.
slow() { echo "trap '' TERM HUP; until systemctl $1 is-system-running | grep -q stopping; do sleep 0.2; done; sleep 12"; }
boot() {
  docker start "$box" > /dev/null
  soon 90 "the system" up
  if [ "$way" = login ]; then
    root systemd-run --quiet --unit=login --uid=tester -p PAMName=login sh -c "$(slow --system)"
  else
    root loginctl enable-linger tester
  fi
  soon 30 "the user's manager" root test -S /run/user/1500/systemd/private
}

keep() { # <name> <program>
  user mkdir -p "/home/tester/at/$1"
  user "$apc" --json run --bg --keep --name "$1" --label "apollo.space-name=$way" --cwd "/home/tester/at/$1" "${@:2}" > /dev/null
}
# An agent that ends as soon as it is asked to, 6 s before the program it runs in.
agent() {
  docker exec -i -u tester -w /home/tester "$box" sh -c 'cat > agent && chmod 755 agent' << 'END'
#!/bin/sh
echo "$1" >> said
echo "$$" > pid
trap 'exit 0' TERM HUP
while :; do sleep 0.1; done
END
  keep agent sh -c '/home/tester/agent first & trap "" TERM HUP; wait; sleep 6; exit 1'
  soon 10 "the agent" user test -s at/agent/pid
  local pid command
  pid=$(user cat at/agent/pid)
  command='{"terminal":"agent","argv":["/home/tester/agent","again"],"pid":'$pid'}'
  user sh -c "echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"terminal.resume\",\"params\":$command}' | $apc connect" \
    | jq -e .result > /dev/null
}
place='{address, name, labels, cwd}'
answers() { user "$apc" read "$1" | grep back:42 > /dev/null; }

for way in linger login exit; do
  docker rm -f "$box" > /dev/null 2>&1 || :
  docker create --name "$box" --privileged --cgroupns=private --tmpfs /run --tmpfs /run/lock -e container=docker "$box" > /dev/null
  boot
  user mkdir -p /home/tester/.local/bin
  docker exec -i -u tester "$box" sh -c "cat > $apc.new && chmod 755 $apc.new && mv $apc.new ${apc%apc}apollo-core && ln -s apollo-core $apc" < "$bin"
  user "$apc" server start > /dev/null

  # What a terminal's program can be in, and end with: as `docker exec` does.
  if [ "$way" = exit ]; then who=(user) scope=--user; else who=(root) scope=--system; fi
  "${who[@]}" systemd-run "$scope" --quiet --unit=inside sleep infinity
  inside=$("${who[@]}" systemctl "$scope" show -P MainPID inside)
  if [ "$way" = exit ]; then
    core=$(user systemctl --user list-units --plain --no-legend 'apollo-core-serve-*' | cut -d' ' -f1)
    user systemd-run --user --quiet --unit=slow -p "After=$core" sh -c "$(slow --user)"
  fi

  keep failed sh -c 'exit 3'
  agent
  back=(inside) closed=()
  for sh in sh bash dash zsh; do
    keep "idle-$sh" "$sh"
    keep "busy-$sh" "$sh"
    keep "closed-$sh" "$sh"
    user "$apc" send "busy-$sh" 'sleep 1000' > /dev/null
    soon 10 "sleep in $sh" is "busy-$sh" '.foreground | tostring | contains("sleep")'
    back+=("idle-$sh" "busy-$sh") closed+=("closed-$sh")
  done
  keep inside sh -c "tail -s 0.1 --pid=$inside -f /dev/null; exit 1"
  sleep 6 # `failed` is no part of the shutdown, whatever the clock says
  for t in "${closed[@]}"; do
    user "$apc" send "$t" exit > /dev/null
    soon 10 "the end of $t" is "$t" '.state == "finished" and .exit_code == 0'
  done
  before=$(each "$place")
  [ "$way" != login ] || ! root test -e /var/lib/systemd/linger/tester || wrong "it lingers"

  began=$SECONDS
  if [ "$way" = exit ]; then
    user systemctl --user exit
    soon 120 "the end of the user's manager" root sh -c '! systemctl is-active --quiet user@1500'
    echo "$way: the user's manager ended in $((SECONDS - began)) s"
    root systemctl start user@1500
  else
    root systemctl poweroff || : # it may take this command along
    code=$(timeout 120 docker wait "$box")
    echo "$way: the system went off in $((SECONDS - began)) s, with $code"
    boot
  fi
  user "$apc" server start > /dev/null

  for t in "${back[@]}"; do
    for _ in $(seq 50); do ! is "$t" '.pid' || break; sleep 0.2; done
    if ! is "$t" '.state == "live" and .pid and .argv == ["/bin/bash"]'; then
      wrong "$t is not back"
    else
      user "$apc" send "$t" 'echo back:$((40 + 2))' > /dev/null
      soon 10 "an answer in $t" answers "$t"
    fi
  done
  soon 10 "the agent, again" user grep -q again at/agent/said
  for t in failed "${closed[@]}"; do is "$t" '.state == "finished"' || wrong "$t is back"; done
  after=$(each "$place")
  [ "$after" = "$before" ] || { wrong "not at their places"; diff <(echo "$before") <(echo "$after") || :; }
  show
done
[ "$bad" = 0 ] && echo "every kept terminal came back, and no closed one"
