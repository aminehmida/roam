# Scenario 5: handoff and freshness (DESIGN.md §11, Appendix A "Leave the
# laptop", "A machine dropped off").
#
# Note on timing: `docker network disconnect` drops packets silently, like a
# laptop losing Wi-Fi, so Syncthing notices only at its ping timeout (about
# 2.5 to 8 minutes here, "read timeout" in its log). The waits below allow
# 600s for that.

two_machines
share_acme

say "handoff: send everything now and confirm"
on_ok laptop 'cd ~/src/acme && for i in $(seq 1 14); do echo "note $i" > docs/h$i.md; done'
on laptop 'cd ~/src/acme && roam handoff'
if [ "$RC" -eq 0 ]; then pass "handoff exits 0"; else fail "handoff exits 0" "$OUT"; fi
check_out "handoff: desktop has everything, safe to close" 'desktop has everything, safe to close'
# The promise: when handoff says so, desktop already has the files.
check "desktop has all 14 files when handoff returns" desktop \
  'for i in $(seq 1 14); do grep -qx "note $i" ~/src/acme/docs/h$i.md || exit 1; done'
check "laptop's state file records the handoff" laptop \
  'jq -e ".handoff.peers == [\"desktop\"]" ~/.roam/machines/laptop.json'

say "laptop shuts down right after the handoff"
power_off laptop
check_wait "desktop: clean-handoff state after an immediate stop" 60 desktop \
  'cd ~/src/acme && roam status | grep -q "laptop handed off at"'
on desktop 'cd ~/src/acme && roam status'
check_not_out "desktop: no 'without a handoff' warning after a handoff" 'without a handoff'
# Diagnostics only (driver.log): what desktop knows when it judges.
on desktop 'cat ~/.roam/machines/laptop.json; st-api get /rest/system/connections | jq -c ".connections[] | {connected, at}"; cd ~/src/acme && roam status'

say "same, but the handoff record is given time to reach desktop first"
power_on laptop
require_wait "laptop reconnects" 90 desktop "$(connected_script laptop)"
require_wait "laptop back in sync" 90 laptop "$(in_sync_script '~/src/acme')"
on laptop 'cd ~/src/acme && echo later > docs/later.md && roam handoff'
check_out "second handoff: safe to close" 'desktop has everything, safe to close'
on_ok laptop 'jq -r .handoff.at ~/.roam/machines/laptop.json'
handoff_at=$OUT
# Up to a minute or more: BUG-6 keeps the control folder's state files
# changing, and a pull that loses that race waits 1 min before retrying.
check_wait "the handoff record reaches desktop" 180 desktop \
  "test \"\$(jq -r .handoff.at ~/.roam/machines/laptop.json)\" = '$handoff_at'"
power_off laptop
check_wait "desktop: '✓ laptop handed off at' once the record arrived" 60 desktop \
  'cd ~/src/acme && roam status | grep -q "✓ laptop handed off at"'
# Diagnostics only (driver.log): what desktop knows when it judges.
on desktop 'cat ~/.roam/machines/laptop.json; st-api get /rest/system/connections | jq -c ".connections[] | {connected, at}"; cd ~/src/acme && roam status'

say "laptop loses the network with changes pending, then dies"
power_on laptop
require_wait "laptop reconnects" 90 desktop "$(connected_script laptop)"
require_wait "laptop back in sync" 90 laptop "$(in_sync_script '~/src/acme')"
net_cut laptop
on_ok laptop 'cd ~/src/acme && for i in 1 2 3; do echo "offline $i" > docs/off$i.md; done'
check_wait "laptop: '⚠ offline: 3 files waiting for desktop'" 600 laptop \
  'cd ~/src/acme && roam status | grep -q "offline: 3 files waiting for desktop"'
on laptop 'cd ~/src/acme && roam handoff --timeout 5'
if [ "$RC" -ne 0 ] && printf '%s' "$OUT" | grep -q 'no other machine is online'; then
  pass "laptop: handoff while offline says nobody confirmed, exits non-zero"
else
  fail "laptop: handoff while offline says nobody confirmed, exits non-zero" "exit $RC: $OUT"
fi
check_wait "desktop: '⚠ laptop disconnected … without a handoff'" 600 desktop \
  'cd ~/src/acme && roam status | grep -q "laptop disconnected at .* without a handoff"'
power_kill laptop
on desktop 'cd ~/src/acme && roam status'
check_out "desktop: the warning holds after laptop dies" 'without a handoff'
check_out "desktop: says what to do" 'Open it first, or carry on'
check "desktop does not have the pending files" desktop '! test -e ~/src/acme/docs/off1.md'

say "laptop comes back: the pending files drain"
power_on laptop
wait_for 30 laptop 'cd ~/src/acme && roam status' || true
check_not_out "laptop, rebooted offline: status does not claim acme is not shared" 'not shared with another machine'
net_restore laptop
check_wait "pending files arrive on desktop" 120 desktop \
  'for i in 1 2 3; do grep -qx "offline $i" ~/src/acme/docs/off$i.md || exit 1; done'
check_wait "desktop: in sync with laptop again" 120 desktop "$(in_sync_script '~/src/acme')"
check_wait "laptop: in sync with desktop again" 120 laptop "$(in_sync_script '~/src/acme')"

check "the daemon was only stopped by the power events on laptop" laptop \
  '! grep -v "exited 143" ~/.e2e/daemon-exits 2>/dev/null | grep -q .'
check "no daemon exited on desktop" desktop '! test -s ~/.e2e/daemon-exits'
