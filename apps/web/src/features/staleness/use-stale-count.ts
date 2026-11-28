import { useQuery } from "@tanstack/react-query";

import { api } from "@/utils/api";
import { unwrap } from "@/utils/unwrap";

export function useStaleCount() {
    const query = useQuery({
        queryKey: ["stale-count"],
        queryFn: async () => unwrap(await api.api.chunks.stale.count.get({ query: {} })),
        refetchInterval: 5 * 60 * 1000
    });
    return query.data ?? 0;
}
