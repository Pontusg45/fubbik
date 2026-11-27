import { relations } from "drizzle-orm";
import { index, integer, jsonb, pgTable, primaryKey, text, timestamp, uniqueIndex } from "drizzle-orm/pg-core";

import { user } from "./auth";
import { chunk } from "./chunk";
import { space } from "./space";

export const feature = pgTable(
    "feature",
    {
        id: text("id").primaryKey(),
        name: text("name").notNull(),
        description: text("description"),
        priority: integer("priority").notNull(),
        status: text("status").notNull().default("inactive"),
        color: text("color"),
        userId: text("user_id")
            .notNull()
            .references(() => user.id, { onDelete: "cascade" }),
        createdAt: timestamp("created_at").defaultNow().notNull(),
        updatedAt: timestamp("updated_at")
            .defaultNow()
            .notNull()
            .$onUpdate(() => new Date()),
        /** Branch overlay binding: both set = overlay for (space, branch), both null = ordinary feature. */
        branch: text("branch"),
        boundSpaceId: text("bound_space_id").references(() => space.id, { onDelete: "set null" })
    },
    table => [
        uniqueIndex("feature_user_name_idx").on(table.userId, table.name),
        uniqueIndex("feature_user_priority_idx").on(table.userId, table.priority)
    ]
);

export const featureSpace = pgTable(
    "feature_space",
    {
        featureId: text("feature_id")
            .notNull()
            .references(() => feature.id, { onDelete: "cascade" }),
        spaceId: text("space_id")
            .notNull()
            .references(() => space.id, { onDelete: "cascade" })
    },
    table => [primaryKey({ columns: [table.featureId, table.spaceId] })]
);

export const chunkFeatureDelta = pgTable(
    "chunk_feature_delta",
    {
        id: text("id").primaryKey(),
        chunkId: text("chunk_id")
            .notNull()
            .references(() => chunk.id, { onDelete: "cascade" }),
        featureId: text("feature_id")
            .notNull()
            .references(() => feature.id, { onDelete: "cascade" }),
        delta: jsonb("delta").notNull().$type<Record<string, unknown>>(),
        /** Write counter for optimistic concurrency on branch overlays. */
        version: integer("version").notNull().default(1),
        createdAt: timestamp("created_at").defaultNow().notNull(),
        updatedAt: timestamp("updated_at")
            .defaultNow()
            .notNull()
            .$onUpdate(() => new Date())
    },
    table => [
        uniqueIndex("chunk_feature_delta_chunk_feature_idx").on(table.chunkId, table.featureId),
        index("chunk_feature_delta_feature_idx").on(table.featureId)
    ]
);

export const userActiveFeature = pgTable(
    "user_active_feature",
    {
        userId: text("user_id")
            .notNull()
            .references(() => user.id, { onDelete: "cascade" }),
        featureId: text("feature_id")
            .notNull()
            .references(() => feature.id, { onDelete: "cascade" })
    },
    table => [primaryKey({ columns: [table.userId, table.featureId] })]
);

export const featureRelations = relations(feature, ({ one, many }) => ({
    user: one(user, { fields: [feature.userId], references: [user.id] }),
    spaces: many(featureSpace),
    deltas: many(chunkFeatureDelta),
    activeUsers: many(userActiveFeature)
}));

export const featureSpaceRelations = relations(featureSpace, ({ one }) => ({
    feature: one(feature, { fields: [featureSpace.featureId], references: [feature.id] }),
    space: one(space, { fields: [featureSpace.spaceId], references: [space.id] })
}));

export const chunkFeatureDeltaRelations = relations(chunkFeatureDelta, ({ one }) => ({
    chunk: one(chunk, { fields: [chunkFeatureDelta.chunkId], references: [chunk.id] }),
    feature: one(feature, { fields: [chunkFeatureDelta.featureId], references: [feature.id] })
}));

export const userActiveFeatureRelations = relations(userActiveFeature, ({ one }) => ({
    user: one(user, { fields: [userActiveFeature.userId], references: [user.id] }),
    feature: one(feature, { fields: [userActiveFeature.featureId], references: [feature.id] })
}));
