import { api } from "./api";
import { unwrap } from "./unwrap";

// Typed helpers for common API patterns that Eden can't type correctly
// (path-parameterized sub-resources like /chunks/:id/archive)
//
// All five routes here (archive/restore/archived/bulk-update/enrich) are on
// Rust now.

export async function archiveChunk(id: string) {
    const { error } = await api.api.chunks({ id }).archive.post();
    if (error) throw new Error("Failed to archive chunk");
}

export async function restoreChunk(id: string) {
    const { error } = await api.api.chunks({ id }).restore.post();
    if (error) throw new Error("Failed to restore chunk");
}

export async function getArchivedChunks() {
    return unwrap(await api.api.chunks.archived.get());
}
