export type HttpDispatch = (id: string, method: string, body: string) => void

export interface ApplicationData {
  state: Object
  endpoint_id: string
}

export type Outcome = 'not_sent' | 'rejected' | 'unknown'
interface Failure {
  message: string
  request_id: string | null
  outcome: Outcome
}
export interface NotConfiguredError extends Failure {
  kind: 'not_configured'
  reason: 'service_not_set'
}
export interface NotBoundError extends Failure {
  kind: 'not_bound'
  reason: 'binding_required' | 'binding_revoked' | 'invalid_credential'
}
export interface NetworkFailure extends Failure {
  kind: 'network'
  reason: 'connect_failed' | 'connect_timeout' | 'connection_lost' | 'send_failed' | 'receive_failed' |
    'request_timeout' | 'invalid_response' | 'response_too_large'
}
export interface CancelledError extends Failure {
  kind: 'cancelled'
  reason: 'user_requested' | 'service_changed' | 'network_closed'
}
export interface ServicesError extends Failure {
  kind: 'services'
  reason: 'rejected'
  status: number
  source: string
  code: string
}
export interface InvalidRequestError extends Failure {
  kind: 'invalid_request'
  reason: 'invalid_method' | 'invalid_body' | 'invalid_header' | 'invalid_query' | 'invalid_path' | 'invalid_timeout' |
    'request_too_large' | 'invalid_service' | 'invalid_device_name' | 'invalid_invitation' | 'expired_invitation' |
    'invitation_target_mismatch'
}
export type ResponsError = NotConfiguredError | NotBoundError | NetworkFailure |
  CancelledError | ServicesError | InvalidRequestError

export interface BindingCredential { token: string; bound_at: number }
export interface Unbound { status: 'unbound' }
export interface BindingInProgress { status: 'binding' }
export interface BindingFailed { status: 'failed'; error: ResponsError }
export interface Bound { status: 'bound'; credential: BindingCredential }
export type BindingState = Unbound | BindingInProgress | BindingFailed | Bound
export interface Invitation {
  version: number
  pairing_id: string
  endpoint_id: string
  relay_url: string
  relay_token: string
  pairing_token: string
  expires_at: number
}
export interface AutoBinding { invitation: Invitation; device_name: string }
export interface ServiceConfiguration {
  endpoint_id: string
  relay_url: string
  relay_token: string
  binding: BindingState
  auto_binding?: AutoBinding
}
export interface ServiceState extends ServiceConfiguration { generation: number }
export interface ServiceRequest {
  method: string
  path: string
  query: QueryParameter[]
  headers?: HeaderField[]
  body?: Object | null
}

export interface ServiceResponse {
  request_id: string
  status: number
  headers: HeaderField[]
  data: Object | null
  generation: number
}

export interface ServiceDeviceStatus { name: string; device_type: 'computer' }
export type DeviceConnection = 'checking' | 'local_network_unavailable' | 'relay_unavailable' | 'computer_offline' | 'online'
export interface StatusSnapshot {
  agent_shell_sessions: AgentShellSession[] | null
  mail: MailStatus | null
  mail_activity: MailActivity | null
  slack: SlackStatus | null
  generation: number
  endpoint_id: string | null
  checked_at: number
  connection: DeviceConnection
  reconnecting: boolean
  error: ResponsError | null
  status: Object | null
  service: ServiceDeviceStatus | null
}
export type MailSyncPhase = 'queued' | 'downloading' | 'indexing' | 'refreshing' | 'completed' | 'failed' | 'unknown'
export interface MailSyncProgress { id: string; phase: MailSyncPhase }
export interface MailSyncSnapshot extends MailSyncProgress { messages: string[]; error: string | null }
export interface MailStatus {
  unread_count: number | null
  unread_subjects: string[]
  unread_message_ids: string[]
  sync_runs: MailSyncProgress[]
}
export interface MailActivity { sync: MailSyncSnapshot | null; receiving: boolean; error: ResponsError | null }
export interface MailContent {
  subject: string
  from: string
  to: string
  cc: string
  date: string
  body: string
  html: string
  attachments: MailAttachment[]
}
export interface MailAttachment { index: number; name: string }

export interface MailStatusChanged {
  endpoint_id: string | null
  generation: number
  status: MailStatus | null
  activity: MailActivity | null
}
export interface SlackPreview {
  id: string
  title: string
  team_name: string
  unread_count: number
  preview: string
  through_ts: string | null
}
export interface SlackStatus { unread_previews: SlackPreview[] }
export interface SlackStatusChanged { generation: number; status: SlackStatus | null }

export type AlertLevel = 'info' | 'warning' | 'error'
export interface AlertSummary {
  id: string
  app: string | null
  title: string
  body: string | null
  level: AlertLevel
  created_at: number
  updated_at: number
}
export interface AlertStatusChanged { generation: number; alerts: AlertSummary[] | null }

export type AgentShellPhase = 'idle' | 'starting' | 'running' | 'waiting_input' | 'completed' |
  'cancelled' | 'failed' | 'disconnected' | 'unknown'
export interface AgentShellSessionMode { id: string; name: string }
export interface AgentShellSession {
  id: string; agent_id: string | null; title: string | null; phase: AgentShellPhase; stop_reason: string | null
  current_model_id: string | null; current_model_name: string | null
  current_mode: AgentShellSessionMode | null
}
export interface AgentShellAgent { id: string; name: string; icon: string | null }
export interface AgentShellProject { id: string; name: string; path: string | null }
export interface AgentShellHistorySession { id: string; title: string | null; updated_at: string | null }
export interface AgentShellCommand { name: string; description: string; input_hint: string | null }
export interface AgentShellSessionOption { id: string; name: string; description: string | null }
export interface AgentShellSessionMetadata {
  commands: AgentShellCommand[]
  models: AgentShellSessionOption[]
  current_model_id: string | null
  modes: AgentShellSessionOption[]
  current_mode: AgentShellSessionMode | null
}
export interface AgentShellBlock {
  id: string
  kind: string
  title: string | null
  text: string
  parent_id: string | null
  collapsed: boolean | null
  permission: AgentShellPermission | null
}
export interface AgentShellPermissionOption { option_id: string; kind: string; label: string }
export interface AgentShellPermission {
  id: string
  title: string | null
  tool_kind: string | null
  options: AgentShellPermissionOption[]
}
export interface AgentShellConversationSplice {
  index: number
  delete_count: number
  blocks: AgentShellBlock[]
}
export interface AgentShellConversationChange {
  phase: 'loading' | 'ready' | 'reconnecting' | 'closed' | 'error'
  splices: AgentShellConversationSplice[]
  message: string | null
}

export type XbloomModel = 'studio' | 'original'
export type XbloomCupType = 'xpod' | 'omni' | 'other'
export type XbloomPattern = 'center' | 'spiral' | 'circle'

export interface RecipeSummary {
  id: string
  title: string
  model: XbloomModel | null
  cup_type: XbloomCupType | null
  dose_g: number | null
  water_ml: number | null
  pour_count: number
}

export interface XbloomBrewing {
  cup_type: XbloomCupType | null
  dose_g: number | null
  water_ratio: number | null
  water_ml: number | null
  grinder_enabled: boolean | null
  grind_size: number | null
  rpm: number | null
  bypass_enabled: boolean | null
  bypass_ml: number | null
  bypass_temp_c: number | null
}

export interface XbloomPour {
  volume_ml: number | null
  temperature_c: number | null
  flow_ml_s: number | null
  pattern: XbloomPattern | null
  pause_s: number | null
  vibrate_before: boolean | null
  vibrate_after: boolean | null
}

export interface BrewParameters {
  brewing: XbloomBrewing
  pours: XbloomPour[]
}

export interface XbloomRecipeData {
  title: string
  url: string | null
  tags: string[]
  model: XbloomModel | null
  coffee: string | null
  roaster: string | null
  origin: string | null
  process: string | null
  flavor_notes: string | null
  parameters: BrewParameters
}

export interface XbloomRecipe {
  id: string
  storage: 'library' | 'daily'
  region: string | null
  source: string | null
  saved_on: string | null
  based_on_id: string | null
  data: XbloomRecipeData
}

export type BrewMethod = 'studio' | 'manual'

export interface NewBrewLog {
  title: string
  brewed_at: number
  method: BrewMethod
  recipe_snapshot?: XbloomRecipe | null
  used_parameters?: BrewParameters | null
}

export interface BrewNote {
  text: string
  added_at: number
}

export interface BrewLog {
  id: string
  title: string
  brewed_at: number
  method: BrewMethod
  recipe_snapshot: XbloomRecipe | null
  used_parameters: BrewParameters | null
  notes: BrewNote[]
}

export interface XbloomSyncSummary {
  recipe_count: number
  changed: boolean
}

export interface XbloomSuccess<T> {
  kind: 'ok'
  data: T
}

export interface XbloomRemoteError {
  kind: 'remote'
  error: ResponsError
}

export interface XbloomLocalError {
  kind: 'invalid_input' | 'not_found' | 'storage'
  message: string
}

export type XbloomResult<T> = XbloomSuccess<T> | XbloomLocalError | XbloomRemoteError

export interface DownloadProgress { received_bytes: number; total_bytes?: number }
export interface DownloadedFile { path: string; bytes_written: number }
export interface DownloadFileError {
  kind: 'file'
  reason: 'destination_exists' | 'open_failed' | 'write_failed' | 'publish_failed'
}
export type DownloadError = ResponsError | DownloadFileError

export interface DyVideo {
  id: string
  title: string
  author: string | null
  author_id?: string
  duration_seconds: number | null
  category?: string
  play_count?: number
}
export type DyCollectionKey = { kind: 'search'; keyword: string } |
  { kind: 'author'; author_id: string } | { kind: 'legacy_author'; name: string }
export interface DyCollectionSummary {
  key: DyCollectionKey
  name: string
  favorite: boolean
  loaded_count: number
  total_count: number | null
}
export interface DyCollectionsSnapshot {
  total_count: number
  items: DyCollectionSummary[]
  error: string | null
}
export interface DyViewport { first: number; last: number; forward: boolean }
export interface DyCollectionRow {
  video: DyVideo
  thumbnail_path: string | null
  preview_loading: boolean
}
export interface DyCollectionSnapshot extends DyCollectionSummary {
  position: number
  rows: DyCollectionRow[]
  loading: boolean
  error: string | null
  storage_error: string | null
  can_retry: boolean
}
export interface DyLocalVideo {
  video: DyVideo
  path: string
  thumbnail_path: string | null
  downloaded_at: number
}
export interface DyDownloadTask {
  video: DyVideo
  endpoint: string
  status: 'queued' | 'starting' | 'downloading' | 'saving' | 'completed' | 'failed'
  received: number
  waiting_for_connection: boolean
  total: number | null
  error: string | null
  thumbnail_path: string | null
}
export interface DyOfflineLibrary {
  videos: DyLocalVideo[]
  tasks: DyDownloadTask[]
  error: string | null
}

export type KeyState = 'unlocked' | 'wrapped' | 'absent'
export interface OtpParameters {
  secret: string
  algorithm: string
  digits: number
  period_seconds: number
  label?: string
}
export interface PasswordEntry {
  file: string
  password: string
  login?: string
  url?: string
  otp?: OtpParameters
  /** otp 字段在明文中的原文（otpauth:// URI 或裸 base32），编辑表单预填用 */
  otp_uri?: string
  notes: string
}
export interface TotpCode {
  code: string
  remaining_seconds: number
}
export interface CreateEntryRequest {
  file: string
  password: string
  login?: string | null
  url?: string | null
  otp?: string | null
  notes?: string | null
}
export interface NewPasswordEntry {
  directory: string
  name: string
  password: string
  login?: string | null
  url?: string | null
  otp?: string | null
  notes?: string | null
}
export interface PendingSummary {
  count: number
  /** 本机新建待上传条目数 */
  creates: number
  /** 编辑覆盖待上传条目数（count = creates + overwrites） */
  overwrites: number
  conflicts: string[]
}
export interface SyncReport {
  downloaded: number
  deleted: number
  uploaded: number
  conflicts: string[]
  total_files: number
}
export interface PasswordKeyMaterial {
  armor: string
  passphrase: string | null
}

export interface PasswordRow {
  path: string
  name: string
  subtitle: string
  directory: boolean
  count: number
  otp: boolean
  tinted: boolean
}

export interface PasswordMatchRow {
  file: string
  name: string
  subtitle: string
  tag: string
  tinted: boolean
}

export interface PasswordCatalog {
  total: number
  chips: string[]
  rows: PasswordRow[]
  directory_title: string
  directory_rows: PasswordRow[]
  directories: string[]
}

export interface ArchiveSnapshot {
  endpoint_id: string | null
  items: ArchiveRecord[]
  changes: ArchiveChange[]
  syncing: boolean
  loaded: boolean
  error: string | null
}

export type ArchiveRecord =
  | { state: 'pending', key: string, item: ArchiveLocalItem }
  | { state: 'archived', key: string, item: ArchiveItem }

export interface ArchiveChange {
  sequence: number
  name: string
  kind: 'added' | 'updated' | 'deleted'
  source: 'pending' | 'archived'
  timestamp_ms: number
}

export interface ArchiveLocalItem {
  id: string
  name: string
  phase: 'queued' | 'uploading' | 'conflict'
  progress: number
}

export interface ArchiveItem {
  name: string
  kind: 'text' | 'image' | 'video' | 'audio' | 'document' | 'other'
  size: number
  modified_at: number
  revision: string
  preview: 'text' | 'image' | null
}

export interface ReaderBook {
  id: string
  title: string
  author: string
}

export interface ReaderChapter {
  title: string
  text: string
}

export interface ReaderContent {
  title: string
  chapters: ReaderChapter[]
  chapter: number
  offset: number
}

export interface ReaderPreferences {
  font_size: number
  theme: number
}

export interface ReaderSyncResult {
  updated: number
  removed: number
  failed: number
}

export interface RssFeed {
  id: string
  title?: string
  author?: string
  tags: string[]
  unread_count: number
  entry_count: number
  last_entry_date?: number
}

export interface RssFeedList {
  feeds: RssFeed[]
}

export type RssEntryInclude = 'summary' | 'thumbnail'

export interface RssEntryQuery {
  feed_id?: string
  tag?: string[]
  unread?: boolean
  q?: string
  since?: number
  until?: number
  limit?: number
  cursor?: string
  include?: RssEntryInclude[]
}

export interface RssEntryFilter {
  feed_id?: string
  tag?: string[]
  unread?: boolean
  q?: string
  since?: number
  until?: number
}

export interface RssEntrySummary {
  id: string
  title: string
  link?: string
  date: number
  feed_id: string
  feed_title?: string
  tags: string[]
  has_enclosures: boolean
  summary?: string
  thumbnail?: string
}

export interface RssEntryList {
  entries: RssEntrySummary[]
  has_more: boolean
  next_cursor?: string
}

export interface RssEnclosure {
  url: string
  type?: string
  length?: number
}

export interface RssEntry extends RssEntrySummary {
  content_type?: string
  content?: string
  enclosures: RssEnclosure[]
}

export interface RssReadResult {
  id: string
  read: boolean
}

export interface RssTagRequest {
  ids?: string[]
  filter?: RssEntryFilter
  add_tags?: string[]
  remove_tags?: string[]
}

export interface RssUpdatedResult {
  updated: number
}

export interface RssUpdateResult {
  updating: boolean
  pending_feeds: number
}

export interface RssUpdateProgress {
  updating: boolean
  pending_feeds: number
  last_update: number
}

export interface RssStatus {
  unread_count?: number
  update?: RssUpdateProgress
}

export interface RssUpdateActivity {
  update?: RssUpdateResult
  sending: boolean
  error?: ResponsError
}

export interface RssStatusChanged {
  endpoint_id?: string
  generation: number
  status?: RssStatus
  activity?: RssUpdateActivity
}

export interface RssSuccess<T> {
  kind: 'ok'
  data: T
}

export type RssResult<T> = RssSuccess<T> | ResponsError
