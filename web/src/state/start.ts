// The project the client opens when the URL names none: the server's default
// project if it still exists, else the demo project; the project the screens
// open, one the listing says opens. Pure selectors.
import type { Api } from "../generated/types";

/** Slug of the demo project (the server's `DEMO_SLUG`). */
export const DEMO_SLUG = "demo";

type Entry = Pick<Api.ProjectEntry, "slug"> & { info: Pick<Api.ProjectInfo, "demo"> };

export const demoSlug = (projects: readonly Entry[]): string | null => projects.find((p) => p.info.demo === true)?.slug ?? null;

export function startProject(projects: readonly Entry[], settings: Api.Settings): string | null {
  const preferred = settings.default_project;
  if (preferred && projects.some((p) => p.slug === preferred)) return preferred;
  return demoSlug(projects);
}

type Listing = { projects: readonly Pick<Api.ProjectEntry, "slug">[]; unavailable: readonly Api.UnavailableProject[] };

/**
 * The project the screens open: the route's, once the listing (loaded
 * before the first render) lists it among those that open; not a removed
 * one, nor one saved by a newer release or damaged. Its screens never ask
 * for another.
 */
export function openProject(routed: string | null, listing: Listing | undefined): string | null {
  if (routed === null || listing === undefined) return null;
  return listing.projects.some((p) => p.slug === routed) ? routed : null;
}
