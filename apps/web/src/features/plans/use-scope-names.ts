import { useApiListQuery } from "@/hooks/use-api-query";
import { api } from "@/utils/api";

type Named = { id: string; name: string };

/** id -> name for the caller's spaces (shares the ["spaces"] query cache). */
export function useSpaceNames(): Map<string, string> {
    const query = useApiListQuery<Named>({
        queryKey: ["spaces"],
        queryFn: () => api.api.spaces.get() as unknown as Promise<{ data: Named[]; error: unknown }>
    });
    return new Map((query.data ?? []).map(s => [s.id, s.name]));
}

/** id -> name for the caller's workspaces (shares the ["workspaces"] query cache). */
export function useWorkspaceNames(): Map<string, string> {
    const query = useApiListQuery<Named>({
        queryKey: ["workspaces"],
        queryFn: () => api.api.workspaces.get() as unknown as Promise<{ data: Named[]; error: unknown }>
    });
    return new Map((query.data ?? []).map(w => [w.id, w.name]));
}
