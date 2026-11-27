import { relations } from "drizzle-orm";
import { type AnyPgColumn, index, integer, jsonb, pgTable, text, timestamp, unique, uniqueIndex } from "drizzle-orm/pg-core";

import { user } from "./auth";
import { chunk } from "./chunk";
import { agentRun } from "./coordination";
import { requirement } from "./requirement";
import { space } from "./space";
import { workspace } from "./workspace";

/**
 * Plan: the central unit of work. Holds description, linked requirements,
 * structured analyze fields, and enriched tasks.
 */
export const plan = pgTable(
    "plan",
    {
        id: text("id")
            .primaryKey()
            .$defaultFn(() => crypto.randomUUID()),
        title: text("title").notNull(),
        description: text("description"),
        status: text("status").notNull().default("draft"),
        // draft | analyzing | ready | in_progress | completed | archived — labels, ungated
        userId: text("user_id")
            .notNull()
            .references(() => user.id, { onDelete: "cascade" }),
        spaceId: text("space_id").references(() => space.id, { onDelete: "set null" }),
        workspaceId: text("workspace_id").references(() => workspace.id, { onDelete: "set null" }),
        createdAt: timestamp("created_at").notNull().defaultNow(),
        updatedAt: timestamp("updated_at")
            .notNull()
            .defaultNow()
            .$onUpdate(() => new Date()),
        completedAt: timestamp("completed_at"),
        /**
         * Free-form JSONB for anything the fixed columns don't cover —
         * tokenEstimate, blockedOn, deployment env, external-tool state, etc.
         * Promote a key to a first-class column only after the same shape
         * shows up in multiple callers.
         */
        metadata: jsonb("metadata").$type<Record<string, unknown>>().notNull().default({})
    },
    table => [index("plan_userId_idx").on(table.userId), index("plan_spaceId_idx").on(table.spaceId)]
);

export const planRequirement = pgTable(
    "plan_requirement",
    {
        id: text("id")
            .primaryKey()
            .$defaultFn(() => crypto.randomUUID()),
        planId: text("plan_id")
            .notNull()
            .references(() => plan.id, { onDelete: "cascade" }),
        requirementId: text("requirement_id")
            .notNull()
            .references(() => requirement.id, { onDelete: "cascade" }),
        order: integer("order").notNull().default(0),
        createdAt: timestamp("created_at").notNull().defaultNow()
    },
    t => [uniqueIndex("plan_requirement_unique_idx").on(t.planId, t.requirementId), index("plan_requirement_planId_idx").on(t.planId)]
);

/**
 * plan_analyze_item: one discriminated table holding all five analyze kinds
 * (chunk, file, risk, assumption, question).
 */
export const planAnalyzeItem = pgTable(
    "plan_analyze_item",
    {
        id: text("id")
            .primaryKey()
            .$defaultFn(() => crypto.randomUUID()),
        planId: text("plan_id")
            .notNull()
            .references(() => plan.id, { onDelete: "cascade" }),
        kind: text("kind").notNull(), // chunk | file | risk | assumption | question
        order: integer("order").notNull().default(0),
        chunkId: text("chunk_id").references(() => chunk.id, { onDelete: "cascade" }),
        filePath: text("file_path"),
        text: text("text"),
        metadata: jsonb("metadata").notNull().default({}),
        createdAt: timestamp("created_at").notNull().defaultNow(),
        updatedAt: timestamp("updated_at")
            .notNull()
            .defaultNow()
            .$onUpdate(() => new Date())
    },
    table => [index("plan_analyze_item_planId_idx").on(table.planId), index("plan_analyze_item_chunkId_idx").on(table.chunkId)]
);

export const planTask = pgTable(
    "plan_task",
    {
        id: text("id")
            .primaryKey()
            .$defaultFn(() => crypto.randomUUID()),
        planId: text("plan_id")
            .notNull()
            .references(() => plan.id, { onDelete: "cascade" }),
        title: text("title").notNull(),
        description: text("description"),
        acceptanceCriteria: jsonb("acceptance_criteria").notNull().default([]),
        status: text("status").notNull().default("pending"),
        // pending | in_progress | done | skipped | blocked
        order: integer("order").notNull().default(0),
        createdAt: timestamp("created_at").notNull().defaultNow(),
        updatedAt: timestamp("updated_at")
            .notNull()
            .defaultNow()
            .$onUpdate(() => new Date()),
        /** Project (space) the task touches. */
        spaceId: text("space_id").references(() => space.id, { onDelete: "set null" }),
        /** Agent profile the task is meant for. */
        agentProfile: text("agent_profile"),
        /** Run that currently owns the task. */
        assignedRunId: text("assigned_run_id").references((): AnyPgColumn => agentRun.id, { onDelete: "set null" }),
        /** Path globs the task touches, for overlap detection. */
        paths: text("paths").array().notNull().default([]),
        /** See plan.metadata — same escape-hatch per task. */
        metadata: jsonb("metadata").$type<Record<string, unknown>>().notNull().default({})
    },
    table => [index("plan_task_planId_idx").on(table.planId), unique("plan_task_id_plan_id_unique").on(table.id, table.planId)]
);

export const planTaskChunk = pgTable(
    "plan_task_chunk",
    {
        id: text("id")
            .primaryKey()
            .$defaultFn(() => crypto.randomUUID()),
        taskId: text("task_id")
            .notNull()
            .references(() => planTask.id, { onDelete: "cascade" }),
        chunkId: text("chunk_id")
            .notNull()
            .references(() => chunk.id, { onDelete: "cascade" }),
        relation: text("relation").notNull(), // context | created | modified
        createdAt: timestamp("created_at").notNull().defaultNow()
    },
    t => [uniqueIndex("plan_task_chunk_unique_idx").on(t.taskId, t.chunkId, t.relation), index("plan_task_chunk_taskId_idx").on(t.taskId)]
);

export const planTaskDependency = pgTable(
    "plan_task_dependency",
    {
        id: text("id")
            .primaryKey()
            .$defaultFn(() => crypto.randomUUID()),
        taskId: text("task_id")
            .notNull()
            .references(() => planTask.id, { onDelete: "cascade" }),
        dependsOnTaskId: text("depends_on_task_id")
            .notNull()
            .references(() => planTask.id, { onDelete: "cascade" }),
        createdAt: timestamp("created_at").notNull().defaultNow()
    },
    t => [
        uniqueIndex("plan_task_dependency_unique_idx").on(t.taskId, t.dependsOnTaskId),
        index("plan_task_dependency_taskId_idx").on(t.taskId)
    ]
);

/**
 * External links on plans — GitHub issues, Linear tickets, Slack threads,
 * Figma files, arbitrary URLs. `system` is a loose slug (github/linear/slack/
 * figma/url/...) used by the UI to pick an icon.
 */
export const planExternalLink = pgTable(
    "plan_external_link",
    {
        id: text("id")
            .primaryKey()
            .$defaultFn(() => crypto.randomUUID()),
        planId: text("plan_id")
            .notNull()
            .references(() => plan.id, { onDelete: "cascade" }),
        system: text("system").notNull().default("url"),
        url: text("url").notNull(),
        label: text("label"),
        order: integer("order").notNull().default(0),
        createdAt: timestamp("created_at").notNull().defaultNow()
    },
    t => [index("plan_external_link_planId_idx").on(t.planId)]
);

/** See planExternalLink — same shape for per-task links. */
export const planTaskExternalLink = pgTable(
    "plan_task_external_link",
    {
        id: text("id")
            .primaryKey()
            .$defaultFn(() => crypto.randomUUID()),
        taskId: text("task_id")
            .notNull()
            .references(() => planTask.id, { onDelete: "cascade" }),
        system: text("system").notNull().default("url"),
        url: text("url").notNull(),
        label: text("label"),
        order: integer("order").notNull().default(0),
        createdAt: timestamp("created_at").notNull().defaultNow()
    },
    t => [index("plan_task_external_link_taskId_idx").on(t.taskId)]
);

// Relations
export const planRelations = relations(plan, ({ many, one }) => ({
    requirements: many(planRequirement),
    analyzeItems: many(planAnalyzeItem),
    tasks: many(planTask),
    space: one(space, { fields: [plan.spaceId], references: [space.id] }),
    user: one(user, { fields: [plan.userId], references: [user.id] })
}));

export const planRequirementRelations = relations(planRequirement, ({ one }) => ({
    plan: one(plan, { fields: [planRequirement.planId], references: [plan.id] }),
    requirement: one(requirement, { fields: [planRequirement.requirementId], references: [requirement.id] })
}));

export const planAnalyzeItemRelations = relations(planAnalyzeItem, ({ one }) => ({
    plan: one(plan, { fields: [planAnalyzeItem.planId], references: [plan.id] }),
    chunk: one(chunk, { fields: [planAnalyzeItem.chunkId], references: [chunk.id] })
}));

export const planTaskRelations = relations(planTask, ({ many, one }) => ({
    plan: one(plan, { fields: [planTask.planId], references: [plan.id] }),
    chunks: many(planTaskChunk),
    dependsOn: many(planTaskDependency, { relationName: "blockedBy" }),
    dependents: many(planTaskDependency, { relationName: "blocks" })
}));

export const planTaskChunkRelations = relations(planTaskChunk, ({ one }) => ({
    task: one(planTask, { fields: [planTaskChunk.taskId], references: [planTask.id] }),
    chunk: one(chunk, { fields: [planTaskChunk.chunkId], references: [chunk.id] })
}));

export const planTaskDependencyRelations = relations(planTaskDependency, ({ one }) => ({
    task: one(planTask, {
        fields: [planTaskDependency.taskId],
        references: [planTask.id],
        relationName: "blockedBy"
    }),
    dependsOnTask: one(planTask, {
        fields: [planTaskDependency.dependsOnTaskId],
        references: [planTask.id],
        relationName: "blocks"
    })
}));

export const planExternalLinkRelations = relations(planExternalLink, ({ one }) => ({
    plan: one(plan, { fields: [planExternalLink.planId], references: [plan.id] })
}));

export const planTaskExternalLinkRelations = relations(planTaskExternalLink, ({ one }) => ({
    task: one(planTask, { fields: [planTaskExternalLink.taskId], references: [planTask.id] })
}));

// Inferred types
export type Plan = typeof plan.$inferSelect;
export type NewPlan = typeof plan.$inferInsert;
export type PlanRequirement = typeof planRequirement.$inferSelect;
export type NewPlanRequirement = typeof planRequirement.$inferInsert;
export type PlanAnalyzeItem = typeof planAnalyzeItem.$inferSelect;
export type NewPlanAnalyzeItem = typeof planAnalyzeItem.$inferInsert;
export type PlanTask = typeof planTask.$inferSelect;
export type NewPlanTask = typeof planTask.$inferInsert;
export type PlanTaskChunk = typeof planTaskChunk.$inferSelect;
export type NewPlanTaskChunk = typeof planTaskChunk.$inferInsert;
export type PlanTaskDependency = typeof planTaskDependency.$inferSelect;
export type NewPlanTaskDependency = typeof planTaskDependency.$inferInsert;
export type PlanExternalLink = typeof planExternalLink.$inferSelect;
export type NewPlanExternalLink = typeof planExternalLink.$inferInsert;
export type PlanTaskExternalLink = typeof planTaskExternalLink.$inferSelect;
export type NewPlanTaskExternalLink = typeof planTaskExternalLink.$inferInsert;

export type PlanStatus = "draft" | "analyzing" | "ready" | "in_progress" | "completed" | "archived";
export type PlanTaskStatus = "pending" | "in_progress" | "done" | "skipped" | "blocked";
export type PlanAnalyzeKind = "chunk" | "file" | "risk" | "assumption" | "question";
export type PlanTaskChunkRelation = "context" | "created" | "modified";
