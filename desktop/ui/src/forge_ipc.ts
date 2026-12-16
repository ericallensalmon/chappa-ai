// The pull request page's commands and their DTOs (the Rust `forge` crate's
// shapes, camelCase on the wire). No reply carries a sign-in token: tokens
// are write-only from here (`forgeSetToken`), and the hosts list says only
// whether one is kept.

import { call } from "./ipc";

export type ForgeKind = "github" | "ado";
export type SignIn = "cli" | "token" | "none";

export interface ForgeHostDto {
  kind: ForgeKind;
  /** The web and git host: github.com, git.example.com, dev.azure.com. */
  host: string;
  apiBase: string;
  signIn: SignIn;
  /** Azure DevOps: the organization the sign-in test asks about. */
  organization?: string | null;
}

export interface ForgeHostRowDto extends ForgeHostDto {
  tokenKept: boolean;
}

export interface SignInTestDto {
  who: string;
  host: string;
}

export interface PrRefDto {
  kind: ForgeKind;
  host: string;
  repo: string;
  number: number;
}

export type Vote =
  | "approved"
  | "approvedWithSuggestions"
  | "changesRequested"
  | "rejected"
  | "waiting"
  | "commented"
  | "dismissed"
  | "requested"
  | "none";

export interface ReviewerDto {
  name: string;
  vote: Vote;
  required: boolean;
  isGroup: boolean;
}

export interface PrDetailDto {
  kind: ForgeKind;
  host: string;
  repo: string;
  number: number;
  title: string;
  /** Markdown, as written. */
  description: string;
  state: "open" | "draft" | "merged" | "closed";
  author: string;
  sourceBranch: string;
  targetBranch: string;
  headSha: string;
  targetSha: string | null;
  reviewers: ReviewerDto[];
  mergeable: { state: string; text: string };
  webUrl: string;
  created: string | null;
  updated: string | null;
}

export interface OpenedPrDto {
  id: string;
  pr: PrRefDto;
  detail: PrDetailDto;
  diffAvailable: boolean;
  base: string | null;
  head: string | null;
  notes: string[];
}

export type EntryKind = "file" | "symlink" | "submodule";

export interface PrFileDto {
  path: string;
  oldPath: string | null;
  status: "added" | "modified" | "deleted" | "renamed" | "copied" | "typeChanged" | string;
  additions: number | null;
  deletions: number | null;
  binary: boolean;
  kind: EntryKind;
  oldBlob: string | null;
  newBlob: string | null;
  viewed: boolean;
}

export interface DiffRowDto {
  kind: "context" | "added" | "removed";
  old: number | null;
  new: number | null;
  text: string;
  /** Characters of the line not sent. */
  cut: number;
}

export interface DiffPageDto {
  path: string;
  kind: "text" | "symlink" | "submodule" | "binary" | "large" | "unavailable";
  oldBlob: string | null;
  newBlob: string | null;
  firstRow: number;
  rows: DiffRowDto[];
  page: number;
  pages: number;
  totalRows: number;
  notes: string[];
}

export interface CommentDto {
  id: string;
  author: string;
  body: string;
  created: string | null;
}

export interface ThreadDto {
  id: string;
  path: string | null;
  side: "left" | "right";
  line: number | null;
  originalLine: number | null;
  outdated: boolean;
  resolved: boolean;
  status: string | null;
  comments: CommentDto[];
}

export interface ThreadSetDto {
  inline: ThreadDto[];
  outdated: ThreadDto[];
  general: ThreadDto[];
}

export interface CheckDto {
  name: string;
  state: "success" | "failure" | "pending" | "neutral" | "skipped" | "error";
  description: string;
  kind: string;
  blocking: boolean;
}

export function forgeHosts(): Promise<ForgeHostRowDto[]> {
  return call("forge_hosts");
}

export function forgeSaveHost(host: ForgeHostDto): Promise<void> {
  return call("forge_save_host", { host });
}

export function forgeRemoveHost(kind: ForgeKind, host: string): Promise<void> {
  return call("forge_remove_host", { kind, host });
}

/** Keep a personal access token for a host (write-only). */
export function forgeSetToken(kind: ForgeKind, host: string, token: string): Promise<void> {
  return call("forge_set_token", { kind, host, token });
}

export function forgeClearToken(kind: ForgeKind, host: string): Promise<void> {
  return call("forge_clear_token", { kind, host });
}

export function forgeTest(kind: ForgeKind, host: string): Promise<SignInTestDto> {
  return call("forge_test", { kind, host });
}

export function prOpen(url: string): Promise<OpenedPrDto> {
  return call("pr_open", { url });
}

export function prFiles(id: string): Promise<PrFileDto[]> {
  return call("pr_files", { id });
}

export function prFileDiff(id: string, path: string, page: number): Promise<DiffPageDto> {
  return call("pr_file_diff", { id, path, page });
}

export function prThreads(id: string): Promise<ThreadSetDto> {
  return call("pr_threads", { id });
}

export function prChecks(id: string): Promise<CheckDto[]> {
  return call("pr_checks", { id });
}

export function prSetViewed(id: string, path: string, viewed: boolean): Promise<void> {
  return call("pr_set_viewed", { id, path, viewed });
}

export function prClose(id: string): Promise<void> {
  return call("pr_close", { id });
}
