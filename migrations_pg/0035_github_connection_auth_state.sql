-- GitHub connection auth health.
--
-- One deployed connection held a token GitHub answered 401 to on every call.
-- `sync.notifications` and `sync.starred` read the *viewer's own* data, so they
-- cannot rotate to another account's token the way `sync.releases` can: the
-- scheduler kept minting one doomed task per bucket (146 failed notification
-- syncs in 24 hours from that single connection) and nothing recorded why. These
-- columns make the refusal durable, so the scheduler can stop generating work
-- that can only fail and the settings page can ask the user to re-authorize.
--
-- `auth_invalid_at` is the marker. NULL means no refusal is on record, which is
-- also the only reading of a connection that never failed, so the column is
-- nullable and carries no default. `auth_error` keeps the message the failing
-- lane returned, so the settings page can show the reason and not only the fact.
--
-- Both are text: every application timestamp in this schema is text (the 0015
-- import carries `github_connections` that way) and converting the column family
-- is a separate change. A reader that compares the marker must cast
-- (`auth_invalid_at::timestamptz`); no query does.
--
-- Re-authorizing clears both in `upsert_github_connection`, so the pair has no
-- writer outside that path and the credential-refusal bookkeeping.
--
-- Idempotent: the runtime baseline and the SQLite importer both replay this list.
ALTER TABLE public.github_connections
    ADD COLUMN IF NOT EXISTS auth_invalid_at text;
ALTER TABLE public.github_connections
    ADD COLUMN IF NOT EXISTS auth_error text;

-- No index. The marker is read by primary key when a lane rewrites it, and as
-- `user_id = $1 AND auth_invalid_at IS NULL` inside the scheduler's per-user
-- EXISTS, which walks `idx_github_connections_user_login` and filters the few
-- rows of one user. A partial index on the marker would add a write to every
-- GitHub OAuth bind and save nothing at two active accounts.
