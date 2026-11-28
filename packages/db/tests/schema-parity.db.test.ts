import { describe, it } from "vitest";

import { verifySchema } from "../src/schema-parity";

describe("Drizzle reference schema", () => {
    it("matches the tables created by the Rust SQL migrations", async () => {
        // Given the isolated database migrated by tests/global-setup.ts.
        // When / Then
        await verifySchema(process.env.DATABASE_URL!);
    });
});
