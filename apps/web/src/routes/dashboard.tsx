import { createFileRoute } from "@tanstack/react-router";

import { ErrorBoundary } from "@/components/error-boundary";
import { PageContainer } from "@/components/ui/page";
import { getUser } from "@/features/auth/get-user";
import { ActivePlanCard } from "@/features/dashboard/active-plan-card";
import { StatsBar } from "@/features/dashboard/stats-bar";
import { UnifiedFeed } from "@/features/dashboard/unified-feed";
import { api } from "@/utils/api";
import { unwrap } from "@/utils/unwrap";

export const Route = createFileRoute("/dashboard")({
    component: DashboardPage,
    beforeLoad: async () => {
        let session = null;
        try {
            session = await getUser();
        } catch {}
        return { session };
    },
    loader: async ({ context }) => {
        const qc = context.queryClient;
        if (qc) {
            qc.prefetchQuery({
                queryKey: ["stats"],
                queryFn: async () => unwrap(await api.api.stats.get({ query: {} as any })),
                staleTime: 60_000
            });
        }
    }
});

function DashboardPage() {
    return (
        <PageContainer>
            <div className="mx-auto max-w-3xl space-y-6 py-4">
                <ErrorBoundary fallback={<div className="text-muted-foreground p-2 text-sm">Failed to load stats</div>}>
                    <StatsBar />
                </ErrorBoundary>
                <ErrorBoundary fallback={<div className="text-muted-foreground p-2 text-sm">Failed to load active plan</div>}>
                    <ActivePlanCard />
                </ErrorBoundary>
                <ErrorBoundary fallback={<div className="text-muted-foreground p-2 text-sm">Failed to load feed</div>}>
                    <UnifiedFeed />
                </ErrorBoundary>
            </div>
        </PageContainer>
    );
}
