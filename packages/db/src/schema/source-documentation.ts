import { boolean, pgTable, primaryKey, text, unique } from "drizzle-orm/pg-core";

import { user } from "./auth";
import { chunk } from "./chunk";
import { document } from "./document";
import { space } from "./space";

/** Import ownership of a generated source-documentation document (one per user, space, project and language). */
export const sourceDocumentation = pgTable(
    "source_documentation",
    {
        documentId: text("document_id")
            .primaryKey()
            .references(() => document.id, { onDelete: "cascade" }),
        userId: text("user_id")
            .notNull()
            .references(() => user.id, { onDelete: "cascade" }),
        spaceId: text("space_id")
            .notNull()
            .references(() => space.id, { onDelete: "cascade" }),
        project: text("project").notNull(),
        language: text("language").notNull(),
        extractor: text("extractor").notNull()
    },
    table => [unique().on(table.userId, table.spaceId, table.project, table.language)]
);

/** One documented symbol: its chunk plus the last generated text, kept apart from the editable chunk. */
export const sourceDocumentationSymbol = pgTable(
    "source_documentation_symbol",
    {
        documentId: text("document_id")
            .notNull()
            .references(() => sourceDocumentation.documentId, { onDelete: "cascade" }),
        symbolKey: text("symbol_key").notNull(),
        chunkId: text("chunk_id")
            .notNull()
            .unique()
            .references(() => chunk.id, { onDelete: "cascade" }),
        generatedTitle: text("generated_title").notNull(),
        generatedContent: text("generated_content").notNull(),
        missing: boolean("missing").notNull().default(false)
    },
    table => [primaryKey({ columns: [table.documentId, table.symbolKey] })]
);
