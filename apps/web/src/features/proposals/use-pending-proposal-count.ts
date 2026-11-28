import { useQuery } from "@tanstack/react-query";

import { api } from "@/utils/api";
import { unwrap } from "@/utils/unwrap";

export function usePendingProposalCount(): number {
    const { data } = useQuery({
        queryKey: ["proposals-count"],
        queryFn: async () => unwrap(await api.api.proposals.count.get()),
        refetchInterval: 60_000,
        staleTime: 30_000
    });
    return (data as any)?.pending ?? 0;
}
