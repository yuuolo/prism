#!/bin/bash
# macOS kill switch, live (CI runners have passwordless sudo). Installs the TUN
# service, runs prism-core in TUN mode through it with the kill switch, and
# checks the whole lifecycle:
#   - through the tunnel works; a root process bound to the uplink (not in the
#     core group) can't get out, DNS included; the LAN subnet still can,
#   - the rules follow the utun, and come back after being flushed,
#   - killing the core keeps blocking; killing the service too (launchd
#     restarts it and it takes the rules over),
#   - stopping lifts everything; uninstalling removes the rules and the group.
# The runner's own connections (user runner) pass through an anchor that
# sorts before Prism's, so the job keeps talking to GitHub.
# usage: mac-killswitch-test.sh <prism-service> <prism-core> <svc_client>
set -uo pipefail
SVC="$1" CORE="$2" CLIENT="$3"
ANCHOR=com.apple/100.PrismKillSwitch
RUNNER_ANCHOR=com.apple/050.CIRunner
STATE="/Library/Application Support/Prism Service/data/killswitch.json"
W="$(mktemp -d /tmp/ks.XXXXXX)"
fail=0
ok() { echo "PASS $*"; }
bad() { echo "FAIL $*"; fail=1; }
check() { if eval "$2"; then ok "$1"; else bad "$1"; fi; }

RTOKEN=$(sudo pfctl -E 2>&1 | sed -n 's/^Token : //p')
echo 'pass out quick proto { tcp, udp } from any to any user runner flags any keep state' | sudo pfctl -a "$RUNNER_ANCHOR" -f - 2>/dev/null
( sleep 900; sudo pfctl -a "$ANCHOR" -F all ) >/dev/null 2>&1 &
WATCHDOG=$!
cleanup() {
  sudo "$SVC" uninstall >/dev/null 2>&1
  sudo pfctl -a "$ANCHOR" -F all >/dev/null 2>&1
  sudo pfctl -a "$RUNNER_ANCHOR" -F all >/dev/null 2>&1
  [ -n "$RTOKEN" ] && sudo pfctl -X "$RTOKEN" >/dev/null 2>&1
  kill "$WATCHDOG" 2>/dev/null
}
trap cleanup EXIT

cat > "$W/config.yaml" <<'EOF'
mixed-port: 17890
external-controller: 127.0.0.1:19090
secret: ""
log-level: info
tun:
  enable: true
  auto-route: true
  inet6-address: [fdfe:dcba:9876::1/126]
dns:
  enable: true
  enhanced-mode: redir-host
  nameserver: ['https://1.1.1.1/dns-query']
  proxy-server-nameserver: ['https://1.1.1.1/dns-query']
  default-nameserver: [1.1.1.1]
proxies: []
rules:
  - MATCH,DIRECT
EOF

DEFIF=$(route -n get default | awk '/interface:/{print $2}')
GW=$(route -n get default | awk '/gateway:/{print $2}')
echo "uplink $DEFIF, gateway $GW"
# Root, not in the core group, sockets pinned to the uplink: a direct leak.
direct()     { [ "$(sudo curl -s -o /dev/null -w '%{http_code}' --max-time 8 --interface "$DEFIF" http://1.1.1.1/ || true)" != 000 ]; }
direct_dns() { sudo nc -z -G 3 -w 3 -b "$DEFIF" 8.8.8.8 53 >/dev/null 2>&1; }
direct_ping(){ sudo ping -c 1 -t 3 -b "$DEFIF" 1.1.1.1 >/dev/null 2>&1; }
lan_ping()   { sudo ping -c 1 -t 3 -b "$DEFIF" "$GW" >/dev/null 2>&1; }
lan_dns()    { sudo dig +time=2 +tries=1 @"$GW" example.com A +short 2>/dev/null | grep -Eq '^[0-9.]+$'; }
# Root, routed by the system: into the utun while TUN is up. By address: the
# runner's system DNS is its gateway, which the kill switch blocks (the app
# points the system DNS at public servers, which go into the tunnel).
routed()     { [ "$(sudo curl -s -o /dev/null -w '%{http_code}' --max-time 15 http://1.1.1.1/ || true)" != 000 ]; }
routed_dns() { sudo dig +time=3 +tries=1 @1.1.1.1 example.com A +short 2>/dev/null | grep -Eq '^[0-9.]+$'; }
status()     { "$CLIENT" status | python3 -c "import json,sys; s=json.load(sys.stdin)['status']; print(s.get('running'), s.get('kill_switch'), s.get('kill_switch_error'))"; }
rules()      { sudo pfctl -a "$ANCHOR" -sr 2>/dev/null; }
wait_for()   { for _ in $(seq "$1"); do eval "$2" && return 0; sleep 1; done; return 1; }

check "baseline: a direct connection works" direct
check "baseline: direct DNS over TCP works" direct_dns
lan_ping && LAN=1 || LAN=0
lan_dns && LANDNS=1 || LANDNS=0
echo "gateway answers ping: $LAN, DNS: $LANDNS"

sudo "$SVC" install --user "$(id -u)" --gui "$CLIENT" --core "prism=$CORE" || { bad "install"; exit 1; }
check "install created the core group" "dscl . -read /Groups/_prismcore PrimaryGroupID >/dev/null 2>&1"

"$CLIENT" start prism "$W/config.yaml" --kill-switch >/dev/null || bad "start with the kill switch"
check "rules name the utun" "wait_for 10 'rules | grep -q \"on utun\"'"
IF=$(rules | sed -n 's/^pass out quick on \(utun[0-9]*\) .*/\1/p' | head -1)
echo "utun: $IF"; rules
GID=$(dscl . -read /Groups/_prismcore PrimaryGroupID | awk '{print $2}')
check "core runs with the core group ($GID)" "[ \"\$(ps -o gid= -p \$(pgrep -f 'Prism Service/cores/prism-core') | tr -d ' ')\" = \"$GID\" ]"
check "status: running, kill switch on" "[ \"\$(status)\" = 'True True None' ]"
check "through the tunnel works" routed
check "DNS through the tunnel works" routed_dns
[ "$LANDNS" = 1 ] && check "DNS to the gateway (a LAN DNS leak) is blocked" "! lan_dns"
check "direct connection is blocked" "! direct"
check "direct DNS (TCP 53) is blocked" "! direct_dns"
check "direct ping is blocked" "! direct_ping"
[ "$LAN" = 1 ] && check "the gateway on the LAN still answers" lan_ping

sudo pfctl -a "$ANCHOR" -F all >/dev/null 2>&1
check "flushed rules come back within 7 s" "wait_for 7 'rules | grep -q \"on $IF\"'"
sudo pfctl -d >/dev/null 2>&1
check "pf turned off by someone else is back on within 3 s" "wait_for 3 'sudo pfctl -s info 2>/dev/null | grep -q \"Status: Enabled\"'"
check "after pf came back, direct is blocked" "! direct"

sudo pkill -9 -f 'Prism Service/cores/prism-core'
sleep 3
check "status after killing the core: stopped, kill switch on" "[ \"\$(status)\" = 'False True None' ]"
check "after the core died, routed traffic is blocked" "! routed"
check "after the core died, direct is blocked" "! direct"
echo "--- counters"; sudo pfctl -a "$ANCHOR" -vsr 2>/dev/null | grep -A1 'block drop out quick all'

sudo pkill -9 -f 'Prism Service/prism-service run'
check "launchd restarts the service" "wait_for 20 '\"$CLIENT\" status >/dev/null 2>&1'"
check "the restarted service keeps the rules" "rules | grep -q 'block drop out quick all'"
check "status after the service restart: kill switch on" "[ \"\$(status)\" = 'False True None' ]"
check "after the service restart, direct is blocked" "! direct"

"$CLIENT" stop >/dev/null || bad "stop"
check "stop empties the anchor" "[ -z \"\$(rules)\" ]"
check "stop removes the state file" "! sudo test -e \"$STATE\""
check "after stop, direct works again" direct

echo "--- service log"
sudo tail -30 "/Library/Application Support/Prism Service/data/service.log" 2>/dev/null

"$CLIENT" start prism "$W/config.yaml" --kill-switch >/dev/null || bad "start again"
check "rules loaded again" "wait_for 10 'rules | grep -q \"on utun\"'"
sudo "$SVC" uninstall || bad "uninstall"
check "uninstall empties the anchor" "[ -z \"\$(rules)\" ]"
check "uninstall removes the core group" "! dscl . -read /Groups/_prismcore >/dev/null 2>&1"
check "after uninstall, direct works" direct
exit $fail
