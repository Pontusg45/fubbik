# @fubbik/db

Read-only **Drizzle reference schema** for the PostgreSQL database. It exists for `pnpm db:studio` and as typed
documentation of the tables. It does not own the schema: change the schema with a sqlx migration in
`crates/fubbik-db/migrations/` and then update `src/schema/` to match.

`pnpm --filter @fubbik/db test` checks that this schema and the Rust migrations agree:

```sh
./scripts/test/rust-test-db.sh start
pnpm --filter @fubbik/db test
./scripts/test/rust-test-db.sh stop
```

Vitest creates a uniquely named database on the test server, applies every committed migration, compares its tables
with `src/schema/`, and drops the database. Known, intended differences live in `SCHEMA_DRIFT_ALLOWLIST`
(`src/schema-parity.ts`). It never touches the database named by the application's `DATABASE_URL`.

Set `FUBBIK_TEST_DATABASE_URL` to use another test server with database-creation rights (default
`postgres://postgres:password@localhost:5434/postgres`).
