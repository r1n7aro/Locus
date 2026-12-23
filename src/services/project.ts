import { ipcInvoke } from "./ipc";

export interface WorkspaceRef {
  checkoutId: string;
  expectedGeneration?: number | null;
  expectedMaterializationEpoch?: number | null;
}

export function workspaceMaterializationMatches(
  expected: number | null | undefined,
  actual: number | null | undefined,
): boolean {
  const current = actual ?? 0;
  if (!Number.isSafeInteger(current) || current < 0) return false;
  return expected == null ? current <= 1 : Number.isSafeInteger(expected) && expected >= 0 && expected === current;
}

export function materializationEpochFromParams(params: URLSearchParams): number | undefined {
  const raw = params.get("materializationEpoch");
  if (raw == null || raw === "") return undefined;
  const epoch = Number(raw);
  if (!/^\d+$/.test(raw) || !Number.isSafeInteger(epoch) || epoch < 0) {
    throw new Error("Invalid checkout materialization epoch.");
  }
  return epoch;
}

export function appendMaterializationEpoch(params: URLSearchParams, epoch: number | null | undefined): void {
  if (epoch != null) params.set("materializationEpoch", String(epoch));
}

export interface WorkspaceRuntimeDescriptor {
  knowledgeEnabled?: boolean;
  sessionScopeId?: string;
  projectId: string;
  checkoutId: string;
  root: string;
  workspaceGeneration: number;
  materializationEpoch?: number;
  leaseCount: number;
  /** Services this workspace uses (mode auto or lazy). */
  detectedServices: string[];
  /** `auto`: started on focus and bound when runs start. `lazy`: dormant until a tool or SDK call needs it. */
  serviceModes?: Record<string, WorkspaceServiceMode>;
  /** Locus-managed worktree; entered through its project's source checkout. */
  managedWorktree?: boolean;
}

export type WorkspaceServiceMode = "auto" | "lazy";

/** Mode of one service in the workspace setup dialog. */
export type WorkspaceServiceSetupMode = "auto" | "lazy" | "off";

export interface WorkspaceServiceSetup {
  service: "unity" | "blender";
  /** Unity: a Unity project. Blender: the workspace contains `.blend` files. */
  detected: boolean;
  mode: WorkspaceServiceSetupMode;
}

export interface ServiceBindingSnapshot {
  serviceKind: "unity" | "blender";
  serviceInstanceId: string;
  runtimeGeneration: number;
}

export type WorkspaceServiceStatus =
  | "detected"
  | "dormant"
  | "starting"
  | "running"
  | "suspending"
  | "failed"
  | "stopping"
  | "stopped";

export type WorkspaceServiceReadinessPhase =
  | "starting"
  | "connected"
  | "ready"
  | "reloading"
  | "degraded"
  | "stopped";

export interface WorkspaceServiceStateSnapshot {
  serviceKind: "unity" | "blender";
  activationPolicy: "disabled" | "manual" | "lazy" | "auto";
  identity?: {
    projectId: string;
    checkoutId: string;
    serviceInstanceId: string;
    runtimeGeneration: number;
  } | null;
  status: WorkspaceServiceStatus;
  readiness?: {
    phase: WorkspaceServiceReadinessPhase;
    revision: number;
    detail?: string | null;
  } | null;
  leaseCount: number;
}

export interface WorkspaceCheckoutDescriptor {
  knowledgeEnabled?: boolean;
  /** Repository shared by sibling worktrees within the durable project catalog. */
  sessionScopeId?: string | null;
  checkoutId: string;
  projectId: string;
  root: string;
  normalizedRoot: string;
  lastOpenedAt: number;
  available?: boolean;
  /** Locus-managed worktree; entered through its project's source checkout. */
  managedWorktree?: boolean;
  runtime?: WorkspaceRuntimeDescriptor | null;
}

export function isManagedWorktreeCheckout(checkout: WorkspaceCheckoutDescriptor): boolean {
  return checkout.managedWorktree ?? checkout.runtime?.managedWorktree ?? false;
}

/**
 * The checkout a project is presented and entered through. Managed worktrees
 * are reached from their source checkout, so they never stand in for the
 * project in workspace pickers or labels unless no source checkout is known.
 */
export function projectEntryCheckout(
  project: ProjectContextDescriptor | null | undefined,
  checkout: WorkspaceCheckoutDescriptor | null | undefined,
): WorkspaceCheckoutDescriptor | null {
  if (checkout && !isManagedWorktreeCheckout(checkout)) return checkout;
  const sources = project?.checkouts.filter((candidate) => !isManagedWorktreeCheckout(candidate)) ?? [];
  return sources.find((candidate) => candidate.available !== false)
    ?? sources[0]
    ?? checkout
    ?? project?.checkouts[0]
    ?? null;
}

export interface ProjectContextDescriptor {
  projectId: string;
  detectedServices: string[];
  checkouts: WorkspaceCheckoutDescriptor[];
}

export function projectKnowledgeEnabled(project: ProjectContextDescriptor | undefined): boolean {
  return !project || project.checkouts.some(checkout => checkout.available !== false
    && (checkout.knowledgeEnabled ?? checkout.runtime?.knowledgeEnabled ?? true));
}

export interface WindowPaneWorkspaceContext {
  windowId: string;
  paneId: string;
  focusedCheckoutId: string;
  workspaceGeneration: number;
  materializationEpoch?: number | null;
  activeSessionId?: string | null;
  intentEpoch: number;
  revision: number;
}

export interface WindowIntentEpochSnapshot {
  windowId: string;
  paneId?: string | null;
  intentEpoch: number;
}

export { WORKSPACE_EVENT_NAME } from "./workspaceEventHub";

export interface RoutedWorkspaceEvent<T = unknown> {
  eventName: string;
  streamRevision: number;
  projectId: string;
  checkoutId: string;
  workspaceGeneration: number;
  materializationEpoch?: number | null;
  serviceInstanceId?: string | null;
  serviceGeneration?: number | null;
  payload: T;
}

export interface DirEntry {
  relPath: string;
  name: string;
  isDir: boolean;
}

export interface DirEntriesPage {
  entries: DirEntry[];
  totalCount: number;
  nextOffset: number;
  hasMore: boolean;
}

export interface WorkspaceSearchEntry {
  relPath: string;
  name: string;
  parentPath: string;
  isDir: boolean;
  matchScore: number;
}

export type WorkspaceEntryKind = "file" | "folder" | "other" | "missing";

export interface WorkspaceEntryStat {
  path: string;
  exists: boolean;
  entryKind: WorkspaceEntryKind;
}

export function listProjectContexts(): Promise<ProjectContextDescriptor[]> {
  return ipcInvoke<ProjectContextDescriptor[]>("list_project_contexts");
}

export function listWorkspaceRuntimes(): Promise<WorkspaceRuntimeDescriptor[]> {
  return ipcInvoke<WorkspaceRuntimeDescriptor[]>("list_workspace_runtimes");
}

export function openWorkspace(path: string): Promise<WorkspaceRuntimeDescriptor> {
  return ipcInvoke<WorkspaceRuntimeDescriptor>("open_workspace", { path });
}

export interface WorkspaceSetup {
  isUnityProject: boolean;
  knowledgeEnabled: boolean;
  unityTestToolsEnabled: boolean;
  extraWorkdirs?: import("./extraWorkdirs").ExtraWorkdirStatus[];
  /** Services the setup dialog offers, with detection-based initial modes. */
  services?: WorkspaceServiceSetup[];
}

export function inspectWorkspaceSetup(path: string): Promise<WorkspaceSetup> {
  return ipcInvoke("inspect_workspace_setup", { path });
}

export function saveWorkspaceSetup(path: string, setup: WorkspaceSetup): Promise<WorkspaceSetup> {
  return ipcInvoke("save_workspace_setup", { path, setup });
}

export function removeWorkspace(projectId: string): Promise<boolean> {
  return ipcInvoke<boolean>("remove_workspace", { projectId });
}

export function startWorkspaceUnityService(
  workspaceRef: WorkspaceRef,
): Promise<ServiceBindingSnapshot> {
  return ipcInvoke<ServiceBindingSnapshot>("start_workspace_unity_service", { workspaceRef });
}

export function getWorkspaceServiceStates(
  workspaceRef: WorkspaceRef,
): Promise<WorkspaceServiceStateSnapshot[]> {
  return ipcInvoke<WorkspaceServiceStateSnapshot[]>("get_workspace_service_states", {
    workspaceRef,
  });
}

export function focusWorkspace(
  windowId: string,
  paneId: string,
  workspaceRef: WorkspaceRef,
  intentEpoch: number,
): Promise<WindowPaneWorkspaceContext> {
  return ipcInvoke<WindowPaneWorkspaceContext>("focus_workspace", {
    windowId,
    paneId,
    workspaceRef,
    intentEpoch,
  });
}

export function setActiveWorkspaceSession(
  windowId: string,
  paneId: string,
  activeSessionId: string | null,
  intentEpoch: number,
): Promise<WindowPaneWorkspaceContext> {
  return ipcInvoke<WindowPaneWorkspaceContext>("set_active_session", {
    windowId,
    paneId,
    activeSessionId,
    intentEpoch,
  });
}

export function detachWorkspacePane(
  windowId: string,
  paneId: string,
  intentEpoch: number,
): Promise<boolean> {
  return ipcInvoke<boolean>("detach_workspace_pane", { windowId, paneId, intentEpoch });
}

export function detachWorkspaceWindow(windowId: string, intentEpoch: number): Promise<number> {
  return ipcInvoke<number>("detach_workspace_window", { windowId, intentEpoch });
}

export function listWindowWorkspaceContexts(): Promise<WindowPaneWorkspaceContext[]> {
  return ipcInvoke<WindowPaneWorkspaceContext[]>("list_window_workspace_contexts");
}

export function listWindowWorkspaceIntentEpochs(): Promise<WindowIntentEpochSnapshot[]> {
  return ipcInvoke<WindowIntentEpochSnapshot[]>("list_window_workspace_intent_epochs");
}

export function listRecentDirs(): Promise<string[]> {
  return ipcInvoke<string[]>("list_recent_dirs");
}

export function removeRecentDir(path: string): Promise<string[]> {
  return ipcInvoke<string[]>("remove_recent_dir", { path });
}

export function openDirInFileExplorer(path: string): Promise<void> {
  return ipcInvoke<void>("open_dir_in_file_explorer", { path });
}

export function listDirEntries(
  subPath: string,
  workspaceRef: WorkspaceRef,
): Promise<DirEntry[]> {
  return ipcInvoke<DirEntry[]>("list_dir_entries", { subPath, workspaceRef });
}

export function listDirEntriesPage(
  subPath: string,
  workspaceRef: WorkspaceRef,
  offset = 0,
  limit = 200,
  excludeMeta = false,
  hiddenDirs?: string[],
): Promise<DirEntriesPage> {
  return ipcInvoke<DirEntriesPage>("list_dir_entries_page", {
    subPath,
    offset,
    limit,
    excludeMeta,
    hiddenDirs,
    workspaceRef,
  });
}

export function searchWorkspaceEntries(
  query: string,
  workspaceRef: WorkspaceRef,
  limit = 200,
  hiddenDirs?: string[],
): Promise<WorkspaceSearchEntry[]> {
  return ipcInvoke<WorkspaceSearchEntry[]>("search_workspace_entries", {
    query,
    limit,
    hiddenDirs,
    workspaceRef,
  });
}

export function statWorkspaceEntries(
  paths: string[],
  workspaceRef: WorkspaceRef,
): Promise<WorkspaceEntryStat[]> {
  return ipcInvoke<WorkspaceEntryStat[]>("stat_workspace_entries", { paths, workspaceRef });
}

export function resetAllConfig(): Promise<void> {
  return ipcInvoke("reset_all_config");
}
