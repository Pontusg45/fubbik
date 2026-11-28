# Legacy Drizzle migrations (test fixtures)

The migrations the former Node/Drizzle server applied, frozen here so `tests/connect.rs` can build a legacy database and prove that
`migration::adopt_legacy_drizzle_baseline` upgrades it to the sqlx schema. They are not applied by the server. Do not edit them.
