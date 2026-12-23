import { shallowRef } from "vue";
import { t } from "../i18n";
import { isManagedWorktreeCheckout } from "../services/project";
import { ipcInvoke } from "../services/ipc";
import type {
  ProjectContextDescriptor,
  WorkspaceCheckoutDescriptor,
  WorkspaceRef,
} from "../services/project";
import type { ModelDefaults, SessionSummary } from "../types";

export interface ProjectEntry {
  /** Several independent repositories can share one durable project catalog. */
  key: string;
  context: ProjectContextDescriptor;
  name: string;
  /** Workspace of the project's entry checkout when it is open on the
   * desktop; new sessions need a live workspace. */
  workspaceRef: WorkspaceRef | null;
  checkouts: WorkspaceCheckoutDescriptor[];
  sessions: SessionSummary[];
  error: string | null;
}

export function listProjectContexts(): Promise<ProjectContextDescriptor[]> {
  return ipcInvoke<ProjectContextDescriptor[]>("list_project_contexts");
}

export function listProjectSessions(projectId: string): Promise<SessionSummary[]> {
  return ipcInvoke<SessionSummary[]>("list_project_sessions", { projectId });
}

export function getModelDefaults(): Promise<ModelDefaults> {
  return ipcInvoke<ModelDefaults>("get_model_defaults");
}

function baseName(path: string): string {
  const parts = path.replace(/[\\/]+$/, "").split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

/** Same rule as the desktop picker: projects are entered through their
 * source checkout; managed worktrees only stand in when nothing else exists. */
function entryCheckout(group: WorkspaceCheckoutDescriptor[]): WorkspaceCheckoutDescriptor {
  const sources = group.filter((checkout) => !isManagedWorktreeCheckout(checkout));
  return sources.find((checkout) => checkout.available !== false && checkout.runtime)
    ?? sources.find((checkout) => checkout.available !== false)
    ?? sources[0]
    ?? group[0]!;
}

export function checkoutWorkspaceRef(checkout: WorkspaceCheckoutDescriptor): WorkspaceRef {
  return {
    checkoutId: checkout.checkoutId,
    expectedGeneration: checkout.runtime?.workspaceGeneration ?? null,
    expectedMaterializationEpoch: checkout.runtime?.materializationEpoch ?? null,
  };
}

/** The workspace whose events carry this session: its execution target or
 * default checkout, pinned to that checkout's live runtime when there is one. */
export function sessionWorkspaceRef(project: ProjectEntry, session: SessionSummary): WorkspaceRef | null {
  const target = session.executionTarget?.checkoutId;
  // Old sessions can retain an execution target from an unrelated repository.
  // Prefer a live target only inside the owning repository.
  const checkoutId = target && project.checkouts.some((checkout) => checkout.checkoutId === target)
    ? target
    : session.defaultCheckoutId ?? target ?? project.workspaceRef?.checkoutId;
  const checkout = project.checkouts.find((candidate) => candidate.checkoutId === checkoutId);
  return checkout ? checkoutWorkspaceRef(checkout) : null;
}

/** Top-level conversations only; sub-agent sessions open from their parent. */
function visibleSessions(sessions: SessionSummary[]): SessionSummary[] {
  return sessions
    .filter((session) => !session.parentSessionId)
    .sort((a, b) => b.updatedAt - a.updatedAt);
}

/** Checkouts by id, from the last project list: references in conversations
 * often carry absolute paths, and the session status row needs the root and
 * detected services. Reactive, so a reload updates open sessions. */
const checkouts = shallowRef<ReadonlyMap<string, WorkspaceCheckoutDescriptor>>(new Map());

export function checkoutRoot(checkoutId: string | null | undefined): string | null {
  return checkoutId ? checkouts.value.get(checkoutId)?.root ?? null : null;
}

export function checkoutDescriptor(checkoutId: string | null | undefined): WorkspaceCheckoutDescriptor | null {
  return checkoutId ? checkouts.value.get(checkoutId) ?? null : null;
}

/** Workspaces of a project's checkouts that are open on the desktop. Session
 * events are scoped to the checkout a session runs in, which may be a
 * worktree rather than the project's entry checkout. */
export function liveCheckoutRefs(project: ProjectEntry): WorkspaceRef[] {
  return project.checkouts.filter((checkout) => checkout.runtime).map(checkoutWorkspaceRef);
}

/** Listed sessions by id, for opening one that is not on screen. */
const knownSessions = new Map<string, { session: SessionSummary; project: ProjectEntry }>();
/** Bumped whenever a project's sessions were listed again. */
export const listedSessionsRevision = shallowRef(0);

/** Publish the same snapshot as the home screen, including all sibling repositories. */
export function indexProjects(entries: ProjectEntry[]) {
  knownSessions.clear();
  const next = new Map<string, WorkspaceCheckoutDescriptor>();
  for (const project of entries) {
    for (const checkout of project.checkouts) next.set(checkout.checkoutId, checkout);
    for (const session of project.sessions) knownSessions.set(session.id, { session, project });
  }
  checkouts.value = next;
  listedSessionsRevision.value += 1;
}

export function findListedSession(sessionId: string): {
  session: SessionSummary;
  workspaceRef: WorkspaceRef | null;
  projectName: string;
} | null {
  const known = knownSessions.get(sessionId);
  return known
    ? { session: known.session, workspaceRef: sessionWorkspaceRef(known.project, known.session), projectName: known.project.name }
    : null;
}

function sessionScope(checkout: WorkspaceCheckoutDescriptor): string {
  // Older hosts and unavailable checkouts may lack a repository identity.
  // Fail closed for generated Unity IDs, which are shared by project copies.
  return checkout.sessionScopeId ?? checkout.runtime?.sessionScopeId
    ?? (/^unity-[a-f0-9]{24}$/i.test(checkout.projectId) ? checkout.checkoutId : checkout.projectId);
}

/** Fetch a catalog once, then route each conversation by its durable owner.
 * This also covers checkouts that have no live runtime on the desktop. */
export async function reloadProject(context: ProjectContextDescriptor): Promise<ProjectEntry[]> {
  const groups = new Map<string, WorkspaceCheckoutDescriptor[]>();
  for (const checkout of context.checkouts) {
    const scope = sessionScope(checkout);
    const group = groups.get(scope) ?? [];
    group.push(checkout);
    groups.set(scope, group);
  }

  const byCheckout = new Map<string, ProjectEntry>();
  const entries: ProjectEntry[] = [];
  for (const [scope, group] of groups) {
    const source = entryCheckout(group);
    const entry: ProjectEntry = {
      key: JSON.stringify([context.projectId, scope]),
      context,
      name: baseName(source.root),
      workspaceRef: source.runtime ? checkoutWorkspaceRef(source) : null,
      checkouts: group,
      sessions: [],
      error: null,
    };
    entries.push(entry);
    for (const checkout of group) byCheckout.set(checkout.checkoutId, entry);
  }
  const names = entries.map((entry) => entry.name);
  for (const entry of entries) {
    if (names.indexOf(entry.name) !== names.lastIndexOf(entry.name)) {
      entry.name = entryCheckout(entry.checkouts).root;
    }
  }

  let sessions: SessionSummary[];
  try {
    sessions = visibleSessions(await listProjectSessions(context.projectId));
  } catch (error) {
    for (const entry of entries) entry.error = error instanceof Error ? error.message : String(error);
    return entries;
  }
  const unassigned: SessionSummary[] = [];
  for (const session of sessions) {
    if (session.projectId && session.projectId !== context.projectId) continue;
    const owner = session.defaultCheckoutId ?? session.executionTarget?.checkoutId;
    const entry = owner ? byCheckout.get(owner) : entries.length === 1 ? entries[0] : undefined;
    // Never attach an ambiguous historical conversation to an arbitrary repository.
    (entry?.sessions ?? unassigned).push(session);
  }
  if (unassigned.length) {
    entries.push({
      key: JSON.stringify([context.projectId, null]),
      context,
      name: t("mobile.home.unassigned"),
      workspaceRef: null,
      checkouts: [],
      sessions: unassigned,
      error: null,
    });
  }
  return entries;
}

export async function loadProjects(): Promise<ProjectEntry[]> {
  const contexts = await listProjectContexts();
  const entries = await Promise.all(contexts.map(reloadProject));
  return entries.flat().sort((a, b) => (b.sessions[0]?.updatedAt ?? 0) - (a.sessions[0]?.updatedAt ?? 0));
}
