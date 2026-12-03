# OAuth: what is actually wired, and what is still missing

Local state, 2026-12-03, uncommitted. No provider is ever shown as connected
without a real token exchange, and no credentials are invented.

## The routes that exist (backend)
- `POST /v1/channels/:channel_id/oauth/start` (`backend/src/api.rs`): looks the
  channel up inside the caller's tenant, writes a single-use `oauth_states` row
  (10 minute expiry) and answers
  `{ provider, state, status: "authorizing", adapter: "no_op_scaffold",
  authorization_url: null, note: "OAuth provider credentials and callback
  exchange are not configured" }`.
- `POST /v1/web/accounts/channels` and `POST /v1/web/accounts/:slug/disconnect`
  (`backend/src/web_writes.rs`) make manual channel records and disconnect them.

## What the client does now
`startConnect` in `src/lib/api/accounts.ts` creates/ensures the channel, calls
`/v1/channels/:id/oauth/start`, and only redirects if a URL comes back. With
`authorization_url: null` it returns `unsupported` and the Accounts screen says
"This platform needs OAuth app credentials before it can be linked. The
workspace owner has to add them; nothing was linked." Previously it navigated to
`GET /v1/accounts/oauth/{platform}`, a route that does not exist, so the button
landed on a 404.

## What is missing, exactly
1. No provider credentials are read anywhere in the backend: there is no
   `INSTAGRAM_CLIENT_ID`-style configuration, so the start endpoint cannot build
   an authorize URL. Whoever owns the deployment has to add, per provider they
   want: a client id, a client secret, a redirect URL registered in that
   provider's app dashboard, and a code path that puts them in
   `authorization_url`. None of that is guessable and none should be typed into
   chat.
2. There is no callback route (`/oauth/{provider}/callback` does not exist), so
   even with a URL there is nowhere for the provider to return the code. The
   token exchange and the `channels.status='connected'` write are unimplemented.
3. Nothing in the codebase posts to a real social account.

## So the truthful state of the Accounts screen
Channels can be created and disconnected, and each platform correctly reports
"not connected" in HTTP mode. Pressing connect now fails with a clear,
recorded reason instead of a 404 page. That is the whole of the working surface
until (1) and (2) are supplied.
