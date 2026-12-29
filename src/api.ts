import { invoke } from "@tauri-apps/api/core";

export type Kind = "sqlite" | "postgres" | "mysql" | "mariadb" | "mongodb" | "sqlserver";
export type Service = "none" | "neon" | "supabase" | "planetscale";
export type Status =
  | "RECEIVED" | "BLOCKED" | "PREVIEWING" | "WAITING" | "REJECTED" | "EXPIRED"
  | "CONFLICT" | "APPLYING" | "APPLIED" | "FAILED" | "UNKNOWN" | "UNDONE" | "PARTLY" | "UNVERIFIED";

export type Value =
  | { type: "null" }
  | { type: "int" | "real" | "text"; value: string }
  | { type: "blob"; value: number[] };

export interface RowChange { before: Value[] | null; after: Value[] | null }

export interface TableView {
  table: string;
  linked: boolean;
  columns: string[];
  key: number[];
  setOnApply: number[];
  inserted: number;
  updated: number;
  deleted: number;
  /** Rows in the table before the change, if known. */
  size: number | null;
  rows: RowChange[];
}

export interface Change {
  id: string;
  connectionId: string;
  connectionName: string;
  agent: string;
  reason: string;
  statement: string;
  status: Status;
  message: string;
  createdAt: number;
  expiresAt: number | null;
  finishedAt: number | null;
  summary: string;
}

export interface StructureChange {
  action: "added" | "removed" | "changed" | "renamed"; kind: string; table: string; name: string;
  before: string; after: string; parts: string[];
}

/** What a change of the structure does, measured on the copy. */
export interface MigrationView {
  files: string[]; steps: { sql: string; rows: number | null }[]; changes: StructureChange[];
  lost: { kind: "rows" | "values" | "converted"; table: string; column: string; count: number }[];
  no_undo: string; step_by_step: boolean; lossy: boolean; undoable: boolean;
}

export interface ChangeView extends Change { canUndo: boolean; tables: TableView[]; impacts: string[]; note: string; migration: MigrationView | null }

export type Auth = "password" | "aws" | "google" | "azure";
export type Gateway = "ssh" | "aws" | "google";

export interface Target {
  path?: string; host?: string; port?: number; database?: string; user?: string; tls?: boolean;
  caFile?: string; caOnly?: boolean; clientCert?: string; clientKey?: string;
  ssh?: string; awsInstance?: string; googleInstance?: string; privateIp?: boolean;
  auth?: Auth; awsProfile?: string;
  service?: Service; project?: string; srv?: boolean; authSource?: string; links?: UserLink[];
}

/** A place where databases live. The list comes from Rust. */
export interface Provider {
  id: string; name: string; group: "local" | "cloud" | "hosted"; kinds: Kind[]; hosts: string[];
  example: string; steps: string[]; docs: string; certificate: "public" | "included" | "file" | "fileonly";
  logins: Auth[]; gateways: Gateway[]; service: Service; note: string;
}

export interface Unsupported { name: string; why: string }

/** Something to fix before previews can work. */
export interface Problem { text: string; command: string | null }
export interface CheckUp { version: string; problems: Problem[] }

export interface Settings { askWho: boolean; paused: boolean; notify: boolean; keepDays: number | null; approvalMinutes: number; keepBackups: number; /** In GB. */ largestCopy: number; checkUpdates: boolean; welcomed: boolean; projects: string[]; /** Project folder to the id of its database. */ homes: Record<string, string> }
export interface Overview {
  settings: Settings; canAskWho: boolean; openAtLogin: boolean;
  dataFolder: string; safetyFolder: string; sizes: { history: number; safety: number; backups: number }; version: string;
  /** A newer version that was found. */ newer: string | null; /** The file to replace, on Linux. */ appImage: string | null;
}

export interface Agent {
  id: string; name: string; installed: boolean; state: "off" | "on" | "moved"; file: string; lines: string;
  then: string; byHand: string | null; keptOut: boolean | null;
}
export interface Agents { agents: Agent[]; program: string; problem: string | null }

/** `orders.customerId` points to `customers._id`. */
export interface UserLink { table: string; column: string; parent: string; parentColumn: string }

/** Goes straight to the system keychain. The app never sends it back. */
export interface Login { password: string | null; token: string | null }

export interface Address { kind: Kind; target: Required<Target>; password: string | null; provider: string | null }

export type Environment = "local" | "development" | "preview" | "staging" | "production";
export interface Rules {
  maxRows: number | null; closedTables: string[]; hiddenColumns: string[]; hideSecrets: boolean;
  rowsPerHour: number; blockLoss: boolean; mustBackUp: boolean; askWho: boolean;
  branches: string[]; backUpDays: number | null;
}

export interface Backup {
  id: string; connectionId: string; connectionName: string; createdAt: number; changeId: string | null; size: number;
  made: { tables: number; rows: number; serverFile: string | null; note: string; /** Every value was compared, not only the number of rows. */ compared: boolean };
}

/** What DBGuard found in a project folder. */
export interface Report {
  folder: string; problem: string | null; branch: string | null; frameworks: string[]; orms: string[]; deployments: string[]; docker: string[];
  passwords: { file: string; name: string; database: string | null }[];
  automatic: { file: string; command: string; canDelete: boolean }[];
  servers: { file: string; name: string }[];
  home: string | null; away: boolean;
}

export interface Search { text: string; status: Status[]; database: string; agent: string; since: number; limit: number }
export interface Found { total: number; changes: Change[]; databases: string[]; agents: string[] }
export interface RowPage { table: number; kind: "" | "inserted" | "updated" | "deleted"; text: string; from: number }
export interface Protection { projects: Report[]; servers: [string, string][] }

export interface Connection { id: string; name: string; kind: Kind; target: Required<Target>; allowReads: boolean; allowStructure: boolean; environment: Environment | null; shownAs: Environment; canBackUp: boolean; canRestore: boolean; rules: Rules }

export interface Table {
  name: string;
  columns: { name: string; data_type: string; nullable: boolean; primary_key: boolean }[];
  links: { columns: string[]; references_table: string }[];
}

export const api = {
  connections: () => invoke<Connection[]>("list_connections"),
  addConnection: (name: string, kind: Kind, target: Target, login: Login) =>
    invoke<Connection>("add_connection", { name, kind, target, login }),
  updateConnection: (id: string, name: string, target: Target, login: Login) =>
    invoke<Connection>("update_connection", { id, name, target, login }),
  checkConnection: (id: string) => invoke<CheckUp>("check_connection", { id }),
  providers: () => invoke<[Provider[], Unsupported[]]>("list_providers"),
  trySample: () => invoke<void>("try_sample"),
  readAddress: (text: string) => invoke<Address>("read_address", { text }),
  setLinks: (id: string, links: UserLink[]) => invoke<void>("set_links", { id, links }),
  setRules: (id: string, environment: Environment | null, rules: Rules) => invoke<void>("set_rules", { id, environment, rules }),
  backups: () => invoke<Backup[]>("list_backups"),
  backUp: (id: string) => invoke<Backup>("back_up", { id }),
  restoreBackup: (id: string) => invoke<string>("restore_backup", { id }),
  exportBackup: (id: string, to: string, passphrase: string | null) => invoke<void>("export_backup", { id, to, passphrase }),
  removeBackup: (id: string) => invoke<void>("remove_backup", { id }),
  protection: () => invoke<Protection>("check_protection"),
  stopPreview: (id: string) => invoke<void>("stop_preview", { id }),
  removeConnection: (id: string) => invoke<void>("remove_connection", { id }),
  setAllowReads: (id: string, allow: boolean) => invoke<void>("set_allow_reads", { id, allow }),
  setAllowStructure: (id: string, allow: boolean) => invoke<void>("set_allow_structure", { id, allow }),
  schema: (id: string) => invoke<Table[]>("read_schema", { id }),
  changes: () => invoke<Change[]>("list_changes"),
  search: (wanted: Search) => invoke<Found>("search_changes", { wanted }),
  rows: (id: string, page: RowPage) => invoke<{ total: number; rows: RowChange[] }>("get_rows", { id, page }),
  change: (id: string) => invoke<ChangeView>("get_change", { id }),
  approve: (id: string, backUp: boolean) => invoke<ChangeView>("approve", { id, backUp }),
  reject: (id: string) => invoke<ChangeView>("reject", { id }),
  undo: (id: string) => invoke<ChangeView>("undo", { id }),
  resolveUnknown: (id: string) => invoke<ChangeView>("resolve_unknown", { id }),
  clearHistory: () => invoke<number>("clear_history"),
  overview: () => invoke<Overview>("overview"),
  saveSettings: (settings: Settings) => invoke<void>("save_settings", { settings }),
  setOpenAtLogin: (on: boolean) => invoke<void>("set_open_at_login", { on }),
  notices: () => invoke<string[]>("notices"),
  clearNotices: () => invoke<void>("clear_notices"),
  showFolder: (safety: boolean) => invoke<void>("show_folder", { safety }),
  setZoom: (scale: number) => invoke<void>("set_zoom", { scale }),
  openDocs: (id: string) => invoke<void>("open_docs", { id }),
  checkUpdates: () => invoke<string | null>("check_updates"),
  downloadUpdate: () => invoke<void>("download_update"),
  agents: () => invoke<Agents>("list_agents"),
  connectAgent: (id: string, on: boolean) => invoke<void>("connect_agent", { id, on }),
  keepAgentOut: (on: boolean) => invoke<void>("keep_agent_out", { on }),
};
