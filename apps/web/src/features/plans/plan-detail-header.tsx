import { useNavigate } from "@tanstack/react-router";
import { Archive, Check, Copy, Link2, Printer, Trash2 } from "lucide-react";
import { useState } from "react";

import { ConfirmDialog } from "@/components/confirm-dialog";
import { Button } from "@/components/ui/button";
import { InlineEdit } from "@/components/ui/inline-edit";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "@/components/ui/select";
import { useApiMutation } from "@/hooks/use-api-mutation";
import { api } from "@/utils/api";

import { PlanStatusPill, type PlanStatusValue } from "./plan-status-pill";
import { useWorkspaceNames } from "./use-scope-names";

const ALL_STATUSES: PlanStatusValue[] = ["draft", "analyzing", "ready", "in_progress", "completed", "archived"];

const STATUS_LABEL: Record<PlanStatusValue, string> = {
    draft: "Draft",
    analyzing: "Analyzing",
    ready: "Ready",
    in_progress: "In Progress",
    completed: "Completed",
    archived: "Archived"
};

export interface PlanDetailHeaderProps {
    plan: { id: string; title: string; status: PlanStatusValue; updatedAt: string; workspaceId?: string | null };
    taskCount: { done: number; total: number };
    onUpdate: () => void;
}

export function PlanDetailHeader({ plan, taskCount, onUpdate }: PlanDetailHeaderProps) {
    const navigate = useNavigate();
    const [confirmDelete, setConfirmDelete] = useState(false);
    const [copiedUrl, setCopiedUrl] = useState(false);
    const workspaceNames = useWorkspaceNames();

    const updateMutation = useApiMutation({
        mutationFn: async (patch: Record<string, unknown>) => await api.api.plans({ id: plan.id }).patch(patch),
        errorToast: "Failed to update plan",
        successToast: false,
        onSuccess: () => onUpdate()
    });

    const duplicateMutation = useApiMutation<{ id: string; title: string }, void>({
        mutationFn: async () => await api.api.plans({ id: plan.id }).duplicate.post(),
        errorToast: "Failed to duplicate plan",
        successToast: created => `Duplicated as "${created.title}"`,
        onSuccess: created => navigate({ to: "/plans/$planId", params: { planId: created.id } })
    });

    const deleteMutation = useApiMutation<unknown, void>({
        mutationFn: async () => await api.api.plans({ id: plan.id }).delete(),
        successToast: "Plan deleted",
        errorToast: "Failed to delete plan",
        onSuccess: () => navigate({ to: "/plans" })
    });

    const onCopyUrl = () => {
        navigator.clipboard.writeText(window.location.href);
        setCopiedUrl(true);
        setTimeout(() => setCopiedUrl(false), 1500);
    };

    const progressPct = taskCount.total === 0 ? 0 : Math.round((taskCount.done / taskCount.total) * 100);

    return (
        <div className="bg-background/95 sticky top-0 z-20 -mx-4 border-b px-4 py-3 backdrop-blur">
            <div className="flex items-start gap-3">
                <div className="flex-1">
                    <InlineEdit
                        value={plan.title}
                        onSave={next => {
                            if (next.trim()) updateMutation.mutate({ title: next.trim() });
                        }}
                        className="hover:bg-muted/30 block w-full text-xl font-semibold"
                        inputClassName="bg-transparent text-xl font-semibold p-0 border-0 focus:ring-0"
                        renderDisplay={val => <h1 className="text-xl font-semibold">{val}</h1>}
                    />
                    <div className="text-muted-foreground mt-1 flex items-center gap-2 text-xs">
                        <Select
                            value={plan.status}
                            onValueChange={val => {
                                if (val) updateMutation.mutate({ status: val });
                            }}
                        >
                            <SelectTrigger
                                size="sm"
                                className="h-auto min-h-0 w-auto border-0 bg-transparent p-0 shadow-none hover:opacity-80"
                            >
                                <SelectValue>
                                    <PlanStatusPill status={plan.status} />
                                </SelectValue>
                            </SelectTrigger>
                            <SelectPopup>
                                {ALL_STATUSES.map(s => (
                                    <SelectItem key={s} value={s}>
                                        {STATUS_LABEL[s]}
                                    </SelectItem>
                                ))}
                            </SelectPopup>
                        </Select>
                        <span>•</span>
                        <span className="font-mono">
                            {taskCount.done}/{taskCount.total} tasks
                        </span>
                        <div className="bg-muted h-1 max-w-[120px] flex-1 overflow-hidden rounded">
                            <div className="h-full bg-emerald-500" style={{ width: `${progressPct}%` }} />
                        </div>
                        {plan.workspaceId && (
                            <>
                                <span>•</span>
                                <span title="Workspace this plan spans">
                                    Workspace: {workspaceNames.get(plan.workspaceId) ?? plan.workspaceId}
                                </span>
                            </>
                        )}
                        <span>•</span>
                        <span>Updated {new Date(plan.updatedAt).toLocaleDateString()}</span>
                    </div>
                </div>
                <div className="flex gap-1">
                    <Button variant="ghost" size="sm" title="Copy link" onClick={onCopyUrl}>
                        {copiedUrl ? <Check className="size-4 text-emerald-500" /> : <Link2 className="size-4" />}
                    </Button>
                    <Button variant="ghost" size="sm" title="Print / export" onClick={() => window.print()}>
                        <Printer className="size-4" />
                    </Button>
                    <Button
                        variant="ghost"
                        size="sm"
                        title={plan.status === "archived" ? "Unarchive" : "Archive"}
                        onClick={() => updateMutation.mutate({ status: plan.status === "archived" ? "draft" : "archived" })}
                    >
                        <Archive className="size-4" />
                    </Button>
                    <Button
                        variant="ghost"
                        size="sm"
                        title="Duplicate"
                        onClick={() => duplicateMutation.mutate()}
                        disabled={duplicateMutation.isPending}
                    >
                        <Copy className="size-4" />
                    </Button>
                    <Button variant="ghost" size="sm" title="Delete" onClick={() => setConfirmDelete(true)}>
                        <Trash2 className="size-4" />
                    </Button>
                </div>
            </div>

            <ConfirmDialog
                open={confirmDelete}
                onOpenChange={open => {
                    if (!open) setConfirmDelete(false);
                }}
                title="Delete plan"
                description={`Delete plan "${plan.title}"? All linked tasks, analyze items, and requirement links will be removed. This cannot be undone.`}
                confirmLabel="Delete"
                confirmVariant="destructive"
                onConfirm={() => deleteMutation.mutate()}
                loading={deleteMutation.isPending}
            />
        </div>
    );
}
