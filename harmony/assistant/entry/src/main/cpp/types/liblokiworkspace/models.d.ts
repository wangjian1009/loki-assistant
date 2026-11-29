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
  reason: 'connect_failed' | 'connect_timeout' | 'send_failed' | 'receive_failed' |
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
  reason: 'invalid_method' | 'invalid_body' | 'invalid_query' | 'invalid_path' | 'invalid_timeout' | 'request_too_large' |
    'invalid_service' | 'invalid_device_name' | 'invalid_invitation' | 'expired_invitation' | 'invitation_target_mismatch'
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
  alpn: string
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
  body?: Object | null
}

export interface ServiceResponse {
  request_id: string
  status: number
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
  sync_runs: MailSyncProgress[]
}
export interface MailActivity { sync: MailSyncSnapshot | null; receiving: boolean; error: ResponsError | null }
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
export interface AgentShellSession { id: string; agent_id: string | null; title: string | null; phase: AgentShellPhase; stop_reason: string | null }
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
  current_mode_id: string | null
}
export interface AgentShellBlock {
  id: string
  kind: string
  title: string | null
  text: string
  parent_id: string | null
  collapsed: boolean | null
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

export interface CoffeeBrewing {
  cup_type: string | null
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
export interface CoffeePour {
  volume_ml: number | null
  temperature_c: number | null
  flow_ml_s: number | null
  pattern: string | null
  pause_s: number | null
  vibrate_before: boolean | null
  vibrate_after: boolean | null
}
export interface CoffeeRecipeData {
  title: string
  model: string | null
  brewing: CoffeeBrewing
  pours: CoffeePour[]
}
export interface CoffeeRecipe {
  id: string
  storage: string
  revision: string
  data: CoffeeRecipeData
}
export interface CoffeeBrewEntry {
  id: string
  brewed_at: number
  method: 'studio' | 'manual'
  recipe_id: string | null
  title: string
  note: string | null
}
export interface CoffeeSnapshot {
  recipes: CoffeeRecipe[]
  entries: CoffeeBrewEntry[]
  pending: number
}
export interface CoffeeLocalError {
  kind: 'storage' | 'input'
  message: string
}
export interface CoffeeRemoteError {
  kind: 'remote'
  error: ResponsError
}
export interface CoffeeResult {
  snapshot?: CoffeeSnapshot
  error?: CoffeeLocalError | CoffeeRemoteError
}
