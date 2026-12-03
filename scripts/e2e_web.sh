#!/usr/bin/env bash
# End-to-end checks for the local BrandBuild backend + /v1/web adapter.
# Everything runs against 127.0.0.1:3000 and the local brandbuild database only.
set -uo pipefail
B=http://127.0.0.1:3000
# local dev database password (docker-compose default); never a production secret
PGPW="${PGPW:-brandbuild}"
J=/tmp/bb-jar.txt
F=/tmp/bb-body.json
OUT="$(cd "$(dirname "$0")/.." && pwd)/backend/.dev-mail/outbox.log"
pass=0; fail=0
st() { printf '%-52s %s\n' "$1" "$2"; }
chk() { # name expected actual
  if [ "$2" = "$3" ]; then pass=$((pass+1)); st "ok   $1" "$3"; else fail=$((fail+1)); st "FAIL $1" "expected $2 got $3"; fi
}
code() { curl -s -o $F -w '%{http_code}' "$@"; }

EMAIL="e2e-$(date +%s)@brandbuild.test"
PW="Str0ngPassw0rd!23"

echo "== signup with dev mail sink"
c=$(code -X POST $B/auth/signup -H 'content-type: application/json' \
  -d "{\"name\":\"E2E Tester\",\"identifier\":\"$EMAIL\",\"password\":\"$PW\"}")
chk signup_status 201 "$c"
cat $F; echo

echo "== code from local dev sink"
sleep 0.3
CODE=$(grep "to=$EMAIL " $OUT | tail -1 | sed 's/.*code=//')
st "dev sink code" "${CODE:-<none>}"

echo "== verify email"
c=$(code -X POST $B/auth/code/verify -H 'content-type: application/json' \
  -d "{\"identifier\":\"$EMAIL\",\"code\":\"$CODE\"}")
chk verify_status 200 "$c"

echo "== login"
rm -f $J
c=$(code -c $J -X POST $B/auth/login -H 'content-type: application/json' \
  -d "{\"identifier\":\"$EMAIL\",\"password\":\"$PW\"}")
chk login_status 200 "$c"
c=$(code -b $J $B/v1/web/session); chk session_status 200 "$c"
# A brand-new workspace gets 200 with configured:false, not a 404: the screen
# needs an empty profile to render, and four 404s per page is not a state.
c=$(code -b $J $B/v1/web/brand);   chk brand_absent_is_200 200 "$c"
grep -q '"configured":false' $F && st "ok   brand_absent_unconfigured" "configured:false" || { fail=$((fail+1)); st "FAIL brand_absent_unconfigured" "$(cat $F)"; }
c=$(code -b $J -X POST $B/v1/brand -H 'content-type: application/json' -d '{"name":"E2E Brand","website_url":"https://example.test"}')
chk brand_create_canonical 201 "$c"
c=$(code -b $J $B/v1/web/brand);   chk brand_read_after_create 200 "$c"
python3 -c "import json;d=json.load(open('$F'));print('brand:',d.get('name'),'|',d.get('handle'))" 2>/dev/null

echo "== drafts create / patch / delete / restore"
c=$(code -b $J -X POST $B/v1/web/drafts -H 'content-type: application/json' \
  -d '{"title":"E2E draft","body":"first body","platforms":["ig","li"],"hashtags":["brand"]}')
chk draft_create 200 "$c"
DID=$(python3 -c "import json;print(json.load(open('$F'))['id'])" 2>/dev/null)
st "draft id" "${DID:-<none>}"
c=$(code -b $J -X PATCH $B/v1/web/drafts/$DID -H 'content-type: application/json' \
  -d '{"body":"edited body","platforms":["ig","li","tt"]}')
chk draft_patch 200 "$c"
c=$(code -b $J $B/v1/web/drafts); chk draft_list 200 "$c"
grep -q "edited body" $F && chk draft_patch_visible yes yes || chk draft_patch_visible yes no
c=$(code -b $J -X DELETE $B/v1/web/drafts/$DID); chk draft_delete 200 "$c"
c=$(code -b $J -X POST $B/v1/web/drafts/$DID/restore); chk draft_restore 200 "$c"

echo "== approval flow: submit, approve, undo, changes, undo, reject, undo"
WHEN=$(python3 -c "import datetime;print((datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(days=2)).strftime('%Y-%m-%dT%H:%M:%SZ'))")
c=$(code -b $J -X POST $B/v1/web/posts -H 'content-type: application/json' \
  -d "{\"title\":\"E2E approval\",\"caption\":\"needs review\",\"platforms\":[\"ig\"],\"intent\":\"approval\",\"scheduledAt\":\"$WHEN\"}")
chk post_submit_approval 200 "$c"
PID=$(python3 -c "import json;print(json.load(open('$F'))['id'])" 2>/dev/null)
st "post id" "${PID:-<none>}"
c=$(code -b $J $B/v1/web/approvals); chk approvals_list 200 "$c"
grep -q "$PID" $F && chk approval_visible yes yes || chk approval_visible yes no
c=$(code -b $J -X POST $B/v1/web/posts/$PID/approve); chk approve 200 "$c"
c=$(code -b $J -X POST $B/v1/web/posts/$PID/undo-decision); chk undo_approve 200 "$c"
python3 -c "import json,sys;print('state after undo:',json.load(open('$F')).get('state'))" 2>/dev/null
c=$(code -b $J -X POST $B/v1/web/posts/$PID/request-changes -H 'content-type: application/json' -d '{"note":"tighten the hook"}')
chk request_changes 200 "$c"
c=$(code -b $J -X POST $B/v1/web/posts/$PID/undo-decision); chk undo_changes 200 "$c"
c=$(code -b $J -X POST $B/v1/web/posts/$PID/reject); chk reject 200 "$c"
c=$(code -b $J -X POST $B/v1/web/posts/$PID/undo-decision); chk undo_reject 200 "$c"
c=$(code -b $J -X POST $B/v1/web/posts/$PID/approve); chk approve 200 "$c"
c=$(code -b $J -X POST $B/v1/web/posts/$PID/approve); chk approve_twice_conflict 409 "$c"
c=$(code -b $J -X POST $B/v1/web/posts/$PID/reject); chk reject_after_approve_409 409 "$c"
c=$(code -b $J -X POST $B/v1/web/posts/$PID/request-changes -H 'content-type: application/json' -d '{"note":""}')
chk changes_empty_note_422 422 "$c"

echo "== validation"
c=$(code -b $J -X POST $B/v1/web/drafts -H 'content-type: application/json' -d '{"title":"","body":""}')
chk draft_empty_422 422 "$c"
c=$(code -b $J -X POST $B/v1/web/drafts -H 'content-type: application/json' -d '{"title":"bad","platforms":["myspace"]}')
chk draft_bad_platform_422 422 "$c"
PAST="2020-01-01T00:00:00Z"
c=$(code -b $J -X POST $B/v1/web/posts -H 'content-type: application/json' -d "{\"title\":\"past\",\"caption\":\"x\",\"platforms\":[\"ig\"],\"intent\":\"schedule\",\"scheduledAt\":\"$PAST\"}")
chk schedule_past_422 422 "$c"

echo "== analytics history"
c=$(code -b $J $B/v1/web/analytics/history); chk history 200 "$c"
python3 -c "import json;d=json.load(open('$F'));print('days',len(d['days']),'totals',d['totals'])" 2>/dev/null
# Seed two dated snapshots in this tenant only, then prove the series moves.
TID=$(PGPASSWORD="$PGPW" psql -h 127.0.0.1 -U brandbuild -d brandbuild -tAc "select m.tenant_id from users u join tenant_memberships m on m.user_id=u.id where u.email='$EMAIL'" | tr -d '[:space:]')
SEEDPOST=$(PGPASSWORD="$PGPW" psql -h 127.0.0.1 -U brandbuild -d brandbuild -tAc \
  "insert into posts(tenant_id,state,published_at) values('$TID','published', now()-interval '2 days') returning id" | head -1 | tr -d '[:space:]')
PGPASSWORD="$PGPW" psql -h 127.0.0.1 -U brandbuild -d brandbuild -q -c \
  "insert into metric_snapshots(tenant_id,post_id,captured_at,metrics) values \
   ('$TID','$SEEDPOST',now()-interval '2 days','{\"likes\":25,\"comments\":5}'::jsonb), \
   ('$TID','$SEEDPOST',now()-interval '1 day','{\"likes\":40,\"comments\":10,\"shares\":5}'::jsonb)" >/dev/null
c=$(code -b $J $B/v1/web/analytics/history); chk history_after_seed 200 "$c"
python3 -c "import json;d=json.load(open('$F'));print('totals_after_seed',d['totals'],'last3',d['days'][-3:])" 2>/dev/null
c=$(code -b $J $B/v1/web/analytics/home); chk home_stats 200 "$c"
python3 -c "import json;print([ (c['label'],c['value'],c['spark'][:18]) for c in json.load(open('$F'))])" 2>/dev/null

echo "== accounts"
c=$(code -b $J $B/v1/web/accounts); chk accounts_list 200 "$c"
c=$(code -b $J -X POST $B/v1/channels -H 'content-type: application/json' -d '{"provider":"youtube","display_name":"E2E YT"}')
chk channel_create 201 "$c"
c=$(code -b $J $B/v1/web/accounts); chk accounts_list_after_connect 200 "$c"
SLUG=$(python3 -c "import json;print(json.load(open('$F'))[0]['platform'])" 2>/dev/null)
st "account slug" "${SLUG:-<none>}"
c=$(code -b $J -X DELETE $B/v1/web/accounts/$SLUG); chk account_disconnect 200 "$c"
c=$(code -b $J -X DELETE $B/v1/web/accounts/$SLUG); chk disconnect_is_idempotent 200 "$c"
c=$(code -b $J -X POST $B/v1/web/accounts/$SLUG/cancel); chk account_cancel 200 "$c"

echo "== tenant isolation: another tenant's post id"
OTHER_T=$(PGPASSWORD="$PGPW" psql -h 127.0.0.1 -U brandbuild -d brandbuild -tAc \
  "select id from tenants where id <> '$TID' limit 1" | tr -d '[:space:]')
OTHER=$(PGPASSWORD="$PGPW" psql -h 127.0.0.1 -U brandbuild -d brandbuild -tAc \
  "select id from posts where tenant_id='$OTHER_T' limit 1" | tr -d '[:space:]')
if [ -z "$OTHER" ]; then
  OTHER=$(PGPASSWORD="$PGPW" psql -h 127.0.0.1 -U brandbuild -d brandbuild -tAc \
    "insert into posts(tenant_id,state) values('$OTHER_T','draft') returning id" | head -1 | tr -d '[:space:]')
fi
st "foreign post id" "${OTHER:-<none>}"
if [ -n "$OTHER" ]; then
  c=$(code -b $J $B/v1/web/posts/$OTHER); chk foreign_get_404 404 "$c"
  c=$(code -b $J -X POST $B/v1/web/posts/$OTHER/approve); chk foreign_approve_404 404 "$c"
  c=$(code -b $J -X PATCH $B/v1/web/drafts/$OTHER -H 'content-type: application/json' -d '{"body":"hijack"}')
  chk foreign_patch_404 404 "$c"
  c=$(code -b $J -X POST $B/v1/web/drafts/$OTHER/restore); chk foreign_restore_404 404 "$c"
fi

echo "== unauthenticated"
c=$(code -X GET $B/v1/web/session); chk session_no_cookie_401 401 "$c"
c=$(code -X POST $B/v1/web/drafts -H 'content-type: application/json' -d '{"title":"x","body":"y"}')
chk draft_no_cookie_401 401 "$c"

echo "== logout"
c=$(code -b $J -c $J -X POST $B/v1/web/logout); chk logout 200 "$c"
c=$(code -b $J $B/v1/web/session); chk session_after_logout_401 401 "$c"

echo
echo "PASS=$pass FAIL=$fail"
