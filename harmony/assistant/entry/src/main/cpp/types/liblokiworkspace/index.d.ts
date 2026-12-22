// 原生方法由 Rust NAPI 宏生成。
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

export interface DeviceRecord {
  /** 协议定义的设备稳定身份，档案合并与读数归属都以此为准，框架不解释其内容。 */
stableId: string
  /** 最近一次见到的蓝牙地址，仅用于连接；地址会轮换的设备以其协议身份为准。 */
deviceId: string
  /** 设备类型键，取值同 `DeviceType::as_str`。 */
deviceType: string
  name: string
  boundAtMs: number
  /** 最近一次成功同步的时刻（UTC 毫秒），未同步过为 0。 */
lastSyncMs: number
}

export interface DeviceRegistration {
  deviceId: string
  /** 设备类型键，须为 `DeviceType` 已支持的取值。 */
deviceType: string
  name: string
}

export enum DiarySyncPhase {
  Checking = 0,
  Downloading = 1,
  Uploading = 2
}

export interface DiarySyncProgress {
  phase: DiarySyncPhase
  completed: number
  total: number
  date?: string
  time?: string
  metric?: Metric
  workout?: string
  records: number
}

export interface DiarySyncSummary {
  uploaded: number
  added: number
  requests: number
}

export interface MedicationPlan {
  device: string
  compartment: number
  name: string
  quantity: number
  unit: string
  time: string
}

export interface MedicationItem {
  plan: MedicationPlan
  taken: boolean
}

export interface MedicationGroup {
  time: string
  items: Array<MedicationItem>
  pending: number
}

export interface MedicationDay {
  date: string
  groups: Array<MedicationGroup>
}

export interface MedicationRecord {
  plan: MedicationPlan
  date: string
  takenTime: string
}

export interface ScheduledMedication {
  name: string
  time: string
  weekdays: Array<string>
  quantity: number
  unit: string
}

export interface ConfigField {
  key: string
  label: string
  kind: string
  choices: Array<string>
  value: string
  selected: Array<string>
}

export interface MedicationConfigRecord {
  name: string
  fields: Array<ConfigField>
}

export interface DeviceTransport {
  /** GATT 服务 UUID 的 16 位短标识，大写十六进制，如 `FFB0`。 */
serviceUuid: string
  /** 数据特征值 UUID 的 16 位短标识，收发共用一个特征值。 */
characteristicUuid: string
  /** 需协商的 MTU。默认 ATT 载荷 20 字节装不下单帧历史响应。 */
mtu: number
}

export interface WorkoutRecord {
  date: string
  activity: string
  startTime: string
  endTime: string
  duration: string
  distance?: string
  energy?: string
  averageHeartRate?: string
  maxHeartRate?: string
  source: string
  sourceName: string
}

export interface HealthStepTotal {
  date: string
  steps: number
}

export enum Metric {
  Steps = 0,
  SleepDuration = 1,
  BodyWeight = 2,
  BloodGlucose = 3,
  UricAcid = 4,
  ActiveEnergy = 5
}

export enum TrendDirection {
  Up = 0,
  Down = 1,
  Flat = 2
}

export interface MetricTrend {
  metric: Metric
  /** None = 记录不足，展示层标「记录不足」、不画箭头。 */
direction?: TrendDirection
}

export enum SourceKind {
  HuaweiHealth = 0,
  BleDevice = 1,
  Manual = 2
}

export interface Source {
  kind: SourceKind
  /** 来源标识：平台类型或设备稳定身份。 */
id: string
  /** 来源类型键，供页面映射图标与显示名。 */
deviceType?: string
}

export interface MetricRecord {
  metric: Metric
  /** 按类型固定单位换算后的数值。 */
value: number
  source: Source
  /** 采集日期，YYYY-MM-DD。 */
date: string
  /** 测量时刻（UTC 毫秒）；按天指标恒为 None，设备未提供时也为 None。 */
measuredAtMs?: number
  /** 首次接收时间（UTC 毫秒）；测量时刻缺失时的显示兜底与行排序依据。 */
receivedAtMs: number
  /** 是否待同步到电脑。 */
pending: boolean
}

export interface DraftUploadFile {
  name: string
  path: string
}

export interface CachedAttachment {
  path: string
  name: string
  mime: string
}

function previewMail(source: Uint8Array): Promise<MailContent | null>

function readMailAttachment(source: Uint8Array, index: number): Promise<Uint8Array>

function renderDocument(source: string, format: string): string

export interface WorkspaceOptions {
  directory: string
}

export class Workspace {
  private constructor()
  static open(options: WorkspaceOptions): Promise<Workspace>
  network(): Network
  reader(): Reader
  archive(): Archive
  xbloom(directory: string): Xbloom
  health(): Health
  mail(): Mail
  rss(): Rss
  download(): Download
  alert(): Alert
  slack(): Slack
  password(): Promise<Password>
  agentShell(): AgentShell
  loadState(): ApplicationData
  saveState(state: Object): Promise<void>
  setLocalNetworkAvailable(available: boolean): void
  reconnect(): void
  watchStatus(changed: (snapshot: StatusSnapshot) => void): StatusSubscription
  registerHttpRoute(path: string, methods: string[], dispatch: HttpDispatch): void
  startHttpServer(port: number): string
  respondHttp(id: string, status: number, body: string): void
  stopHttpServer(): Promise<void>
  setService(configuration: ServiceConfiguration): void
  clearService(): void
  service(): ServiceState | null
  parseInvitation(payload: string): Invitation
  shutdown(): Promise<void>
  dy(): Promise<Dy>
}

export class Health {
  private constructor()
  write(huaweiOpenId: string, totals: Array<HealthStepTotal>): Promise<number>
  query(query: RecordQuery): Promise<Array<MetricRecord>>
  trends(): Promise<Array<MetricTrend>>
  workouts(): Promise<Array<WorkoutRecord>>
  registerPillbox(serial: string): Promise<void>
  medicationPlans(): Promise<Array<MedicationPlan>>
  saveMedicationPlan(plan: MedicationPlan): Promise<void>
  clearMedicationPlan(device: string, compartment: number): Promise<void>
  scheduledMedications(): Promise<Array<ScheduledMedication>>
  medicationConfiguration(): Promise<Array<MedicationConfigRecord>>
  newMedicationConfiguration(): MedicationConfigRecord
  saveMedicationConfiguration(original: Array<MedicationConfigRecord>, records: Array<MedicationConfigRecord>): Promise<void>
  medicationDay(): Promise<MedicationDay>
  confirmMedication(date: string, time: string): Promise<void>
  medicationRecords(): Promise<Array<MedicationRecord>>
  pendingCount(): Promise<number>
  syncDiary(full: boolean, progress: (update: DiarySyncProgress) => void): Promise<DiarySyncSummary>
  bindDevice(registration: DeviceRegistration): Promise<DeviceRecord>
  devices(): Promise<Array<DeviceRecord>>
  startDeviceSession(deviceId: string): Promise<HealthDeviceSession>
}

export interface RecordQuery {
  metric?: Metric
  from?: string
  to?: string
  perMetricLimit?: number
}

export interface BleAdvertisement {
  deviceId: string
  name?: string
  rssi: number
  data: Uint8Array
}

export interface DiscoveredDevice {
  deviceId: string
  name?: string
  rssi: number
  deviceType?: string
  /** 协议定义的设备稳定身份，尚未匹配到协议时为空。 */
stableId?: string
}

export class DeviceScan {
  constructor()
  /** 合并本批广播，按首次发现顺序返回本轮扫描的设备列表。 */
 ingest(batch: Array<BleAdvertisement>): Array<DiscoveredDevice>
}

function detectDeviceType(advertisedName: string): string

function deviceTransport(deviceType: string): DeviceTransport

export interface DeviceStep {
  action: string
  /** `action` 为 write 时待发送的字节，其余情况为空。 */
payload: Array<number>
}

export interface DeviceReading {
  measurementId: string
  metric: string
  measuredAtMs?: number
  valueScaled: number
  originalValue: string
  originalUnit: string
}

export class HealthDeviceSession {
  private constructor()
  device(): DeviceRecord
  step(): DeviceStep
  feed(bytes: Uint8Array): Array<DeviceReading>
  readings(): Array<DeviceReading>
  commit(): Promise<number>
}

export class Archive {
  private constructor()
  enqueueText(name: string, text: string, receivedAt: number): Promise<void>
  enqueueFile(name: string, fd: number, receivedAt: number): Promise<void>
  pending(): Promise<number>
  watch(changed: (snapshot: ArchiveSnapshot) => void): ArchiveWatch
  preview(endpointId: string, name: string, onProgress: (received: number, total: number | null) => void, onSuccess: (content: Uint8Array) => void, onError: (error: ResponsError) => void): void
  delete(endpointId: string, name: string, onSuccess: () => void, onError: (error: ResponsError) => void): void
  resume(): void
  refresh(): void
}

export class ArchiveWatch {
  private constructor()
  cancel(): void
}

export class Network {
  private constructor()
  request(request: ServiceRequest, options: RequestOptions, onSuccess: (response: ServiceResponse) => void, onError: (error: ResponsError) => void): RequestHandle
}

export interface QueryParameter {
  name: string
  value: string
}

export interface HeaderField {
  name: string
  value: string
}

export interface RequestOptions {
  timeout_ms: number
}

export class RequestHandle {
  private constructor()
  cancel(): void
}

export class DownloadHandle {
  private constructor()
  cancel(): void
}

export class Download {
  private constructor()
  downloadToFile(downloadId: string, destination: string, onProgress: (progress: DownloadProgress) => void, onSuccess: (file: DownloadedFile) => void, onError: (error: DownloadError) => void): DownloadHandle
}

export class Dy {
  private constructor()
  collections(): DyCollectionsSnapshot
  openCollection(key: DyCollectionKey): DyCollection
  subscribe(changed: () => void): DyCollectionSubscription
  online(): boolean
  openPlayback(videoId: string): Promise<DyPlayback>
  offlineVideos(): DyOfflineLibrary
  importDownloads(contents: string): void
  download(id: string): void
  retryDownload(id: string): void
  cancelDownload(id: string): void
  deleteDownload(id: string): void
}

export class DyPlayback {
  private constructor()
  url(): string
  serverError(): string | null
  close(): void
}

export class DyCollection {
  private constructor()
  snapshot(): DyCollectionSnapshot
  subscribe(changed: (snapshot: DyCollectionSnapshot) => void): DyCollectionSubscription
  setViewport(viewport: DyViewport): void
  forwardScroll(): void
  settle(): void
  setEnabled(enabled: boolean): void
  setFavorite(favorite: boolean): void
  retry(): void
}

export class DyCollectionSubscription {
  private constructor()
  cancel(): void
}

export class Mail {
  private constructor()
  startSync(endpoint: string): void
  message(endpointId: string, messageId: string, onSuccess: (message: Uint8Array) => void, onError: (error: ResponsError) => void): void
  markRead(endpointId: string, messageId: string, onSuccess: () => void, onError: (error: ResponsError) => void): void
  archive(endpointId: string, messageId: string, onSuccess: () => void, onError: (error: ResponsError) => void): void
  trash(endpointId: string, messageId: string, onSuccess: () => void, onError: (error: ResponsError) => void): void
  watchStatus(changed: (snapshot: MailStatusChanged) => void): StatusSubscription
}

export class Rss {
  private constructor()
  feeds(endpoint: string): Promise<RssResult<RssFeedList>>
  entries(endpointId: string, query: RssEntryQuery): Promise<RssResult<RssEntryList>>
  entry(endpoint: string, id: string): Promise<RssResult<RssEntry>>
  setRead(endpoint: string, id: string, read: boolean): Promise<RssResult<RssReadResult>>
  patchTags(endpointId: string, request: RssTagRequest): Promise<RssResult<RssUpdatedResult>>
  startUpdate(endpoint: string, feedId?: string | undefined | null): void
  watchStatus(changed: (snapshot: RssStatusChanged) => void): StatusSubscription
}

export class Password {
  private constructor()
  /** 执行一次增量同步（在线操作），报告下载/删除/上传统计与冲突列表。 */
 sync(endpointId: string, onSuccess: (report: SyncReport) => void, onError: (error: ResponsError) => void): void
  /** 等待电脑导出私钥并解锁，仅向 HUKS 平台适配层返回待包裹材料。 */
 fetchKey(endpointId: string, passphrase: string | null, pending: () => void): Promise<PasswordKeyMaterial>
  /** 用 HUKS 解包出的 armor 私钥与口令解锁内存密钥库。 */
 unlockKey(armor: string, passphrase?: string | undefined | null): Promise<void>
  lock(): void
  keyState(): KeyState
  keyFingerprint(): string | null
  entries(): Array<string>
  browse(directory: string, query: string): PasswordCatalog
  matches(application: string): PasswordMatchRow[]
  /** 读取并解密单个条目（离线可用，须已解锁私钥）；明文只经此返回值出现。 */
 readEntry(file: string): Promise<PasswordEntry>
  decryptToMemory(ciphertextFd: number, plaintextFd: number): Promise<void>
  /** 创建新条目：rPGP 加密写入本地镜像并加入待上传队列，下次 sync 推送服务端。 */
 createEntry(request: NewPasswordEntry): Promise<void>
  /**
 * 编辑既有条目：重新加密覆盖本地镜像并携带基线 ETag 入待上传队列，
 * 下次 sync 以 If-Match 条件覆盖上传。
 */
 updateEntry(request: CreateEntryRequest): Promise<PasswordEntry>
  pending(): PendingSummary
  /** 放弃冲突条目：移出待上传队列并删除本地镜像，下次同步拉回服务端版本。 */
 discardPending(file: string): void
  /** 生成 TOTP 验证码（离线可用）；算法不支持或参数无效返回 null。 */
 totpCode(otp: OtpParameters, nowMs: number): TotpCode | null
}

export class Alert {
  private constructor()
  watchStatus(changed: (snapshot: AlertStatusChanged) => void): StatusSubscription
}

export class Slack {
  private constructor()
  watchStatus(changed: (snapshot: SlackStatusChanged) => void): StatusSubscription
  markRead(endpointId: string, conversationId: string, throughTs: string, onSuccess: () => void, onError: (error: ResponsError) => void): void
}

export class Xbloom {
  private constructor()
  search(query: string): Promise<XbloomResult<RecipeSummary[] | null>>
  recipe(id: string): Promise<XbloomResult<XbloomRecipe | null>>
  sync(): Promise<XbloomResult<XbloomSyncSummary>>
  addBrewLog(input: NewBrewLog): Promise<XbloomResult<BrewLog>>
  brewLogs(limit: number): Promise<XbloomResult<BrewLog[]>>
  addBrewNote(logId: string, text: string): Promise<XbloomResult<BrewLog>>
}

export class AgentShell {
  private constructor()
  listAgents(endpointId: string): Promise<AgentShellAgent[]>
  listProjects(endpointId: string, onSuccess: (projects: AgentShellProject[]) => void, onError: (error: ResponsError) => void): void
  createSession(endpointId: string, projectId: string, agentId: string, resumeSessionId: string | null, onSuccess: (sessionId: string) => void, onError: (error: ResponsError) => void): void
  listHistory(endpointId: string, projectId: string, agentId: string, onSuccess: (sessions: AgentShellHistorySession[]) => void, onError: (error: ResponsError) => void): void
  sessionMetadata(endpointId: string, sessionId: string, onSuccess: (metadata: AgentShellSessionMetadata) => void, onError: (error: ResponsError) => void): void
  setSessionModel(endpointId: string, sessionId: string, modelId: string, onSuccess: (metadata: AgentShellSessionMetadata) => void, onError: (error: ResponsError) => void): void
  setSessionMode(endpointId: string, sessionId: string, modeId: string, onSuccess: (metadata: AgentShellSessionMetadata) => void, onError: (error: ResponsError) => void): void
  watchStatus(changed: (sessions: AgentShellSession[] | null) => void): StatusSubscription
  registerConversation(sessionId: string, changed: (change: AgentShellConversationChange) => void): ConversationSubscription
  sendMessage(sessionId: string, text: string): Promise<ResponsError | null>
  sendDraft(cacheDir: string, endpointId: string, sessionId: string, text: string, files: Array<DraftUploadFile>): Promise<void>
  respondPermission(sessionId: string, permissionId: string, optionId: string): Promise<ResponsError | null>
  restartSession(sessionId: string): Promise<ResponsError | null>
  clearBuffer(sessionId: string): Promise<ResponsError | null>
  closeSession(sessionId: string): Promise<ResponsError | null>
  cacheAttachment(cacheDir: string, sessionId: string, source: string): Promise<CachedAttachment>
  clearSessionAttachments(cacheDir: string, endpointId: string, sessionId: string): Promise<void>
}

export class ConversationSubscription {
  private constructor()
  cancel(): void
}

export class StatusSubscription {
  private constructor()
  cancel(): void
}

export class GpgDecryptor {
  private constructor()
}

function registerGpgDecryptor(decrypt: (ciphertextFd: number, plaintextFd: number) => Promise<void>): GpgDecryptor

export class Reader {
  private constructor()
  list(query: string): Promise<ReaderBook[]>
  cachedBooks(): Promise<Array<string>>
  open(id: string, decryptor: GpgDecryptor, onProgress: (progress: DownloadProgress) => void): Promise<ReaderContent>
  close(): void
  position(id: string, chapter: number, offset: number): void
  preferences(): Promise<ReaderPreferences>
  setPreferences(fontSize: number, theme: number): void
  sync(): Promise<ReaderSyncResult>
}
