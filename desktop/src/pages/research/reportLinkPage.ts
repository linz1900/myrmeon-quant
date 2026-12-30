export type Cursor = { created_at_ns: string; id: string };
export const linkLimit = 25;

// A cursor identifies a boundary, not a stable page number. Replay the requested
// depth from the head so inserts and deletions also repair earlier boundaries.
export async function reportLinkPage<Row>(
  depth: number,
  signal: AbortSignal,
  read: (before?: Cursor) => Promise<{experiments: Row[]; before: Cursor | null}>,
) {
  const pages: Cursor[] = [];
  let page = await read();
  while (pages.length < depth && page.before) {
    signal.throwIfAborted();
    const next = await read(page.before);
    // The tail can disappear between consecutive reads. Keep its predecessor.
    if (!next.experiments.length) {
      page = {...page, before: null};
      break;
    }
    pages.push(page.before);
    page = next;
  }
  const offset = pages.length * linkLimit;
  return {
    experiments: page.experiments,
    pages,
    previous: pages.length ? pages.slice(0, -1) : null,
    next: page.before ? [...pages, page.before] : null,
    range: page.experiments.length ? `${offset + 1}–${offset + page.experiments.length}` : "",
  };
}
