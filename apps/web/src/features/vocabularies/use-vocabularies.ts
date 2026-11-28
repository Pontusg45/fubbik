import { useQuery } from "@tanstack/react-query";
import { BookOpen, CheckSquare, Compass, Database, FileText, Lightbulb, Scale, StickyNote, Wrench, type LucideIcon } from "lucide-react";

import { api } from "@/utils/api";
import { unwrap } from "@/utils/unwrap";

/**
 * Thin client hooks over /api/chunk-types and /api/connection-relations.
 *
 * Vocabularies change rarely — cache aggressively. Consumers shouldn't have
 * to think about loading states for most rendering paths; either use the data
 * when it arrives, or fall back to a sensible default the first render.
 */

const STALE_FOREVER = 1000 * 60 * 60 * 24; // 24h — close enough to "forever" for a React process

export interface ChunkTypeMeta {
    id: string;
    label: string;
    description: string | null;
    icon: string | null;
    color: string;
    examples: string[];
    displayOrder: number;
    builtIn: boolean;
}

export interface ConnectionRelationMeta {
    id: string;
    label: string;
    description: string | null;
    arrowStyle: "solid" | "dashed" | "dotted";
    direction: "forward" | "bidirectional";
    color: string;
    inverseOfId: string | null;
    displayOrder: number;
    builtIn: boolean;
}

export function useChunkTypes(spaceId?: string) {
    return useQuery({
        queryKey: ["chunk-types", spaceId ?? null],
        queryFn: async () => unwrap(await api.api["chunk-types"].get({ query: spaceId ? { spaceId } : ({} as never) })) as ChunkTypeMeta[],
        staleTime: STALE_FOREVER,
        gcTime: STALE_FOREVER
    });
}

export function useConnectionRelations(spaceId?: string) {
    return useQuery({
        queryKey: ["connection-relations", spaceId ?? null],
        queryFn: async () =>
            unwrap(await api.api["connection-relations"].get({ query: spaceId ? { spaceId } : ({} as never) })) as ConnectionRelationMeta[],
        staleTime: STALE_FOREVER,
        gcTime: STALE_FOREVER
    });
}

/**
 * Registry of Lucide icons that can be referenced by name from the chunk_type.icon column.
 * When adding a new icon to the DB, add it here too — unknown icon names fall back to FileText.
 * Keeping this an explicit list (rather than doing dynamic lookup on the whole Lucide catalog)
 * keeps the bundle small and gives us a stable contract for what's renderable.
 */
export const CHUNK_TYPE_ICONS: Record<string, LucideIcon> = {
    StickyNote,
    FileText,
    BookOpen,
    Compass,
    Database,
    CheckSquare,
    Scale,
    Lightbulb,
    Wrench
};

export function resolveChunkTypeIcon(iconName: string | null | undefined): LucideIcon {
    if (!iconName) return FileText;
    return CHUNK_TYPE_ICONS[iconName] ?? FileText;
}

/**
 * Returns metadata for a single chunk type, merging the DB catalog with a sync default
 * so the first render never shows nothing. Prefer this over prop-drilling metadata.
 */
export function useChunkTypeMeta(typeSlug: string | null | undefined, spaceId?: string): ChunkTypeMeta {
    const { data } = useChunkTypes(spaceId);
    const slug = typeSlug ?? "note";
    const match = data?.find(t => t.id === slug);
    if (match) return match;
    return {
        id: slug,
        label: slug.charAt(0).toUpperCase() + slug.slice(1),
        description: null,
        icon: null,
        color: "#8b5cf6",
        examples: [],
        displayOrder: 999,
        builtIn: false
    };
}

/**
 * Mounts at app root. Renders nothing — just kicks off the catalog queries so the
 * react-query cache has `chunk-types` / `connection-relations` populated before
 * sync callers like `relationColor()` need them.
 */
export function VocabularyPrimer() {
    useChunkTypes();
    useConnectionRelations();
    return null;
}
