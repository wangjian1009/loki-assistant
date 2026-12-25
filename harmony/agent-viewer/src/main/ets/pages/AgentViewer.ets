import { common } from "@kit.AbilityKit"
import { KeyboardAvoidMode } from '@kit.ArkUI'
import { AgentAvatar } from '../AgentAvatar'
import { AgentViewerScreen, ViewerAgent, ViewerCommandState, ViewerSession, ViewerSessionPreview,
  ViewerComposerSeed } from '../AgentViewerScreen'
import { ViewerBlock, ViewerForm, ViewerFormField, ViewerFormOption, ViewerPermission, ViewerPermissionOption } from '../ConversationLayout'
import { ViewerAttachment, ViewerAttachmentPreview } from '../ConversationAttachmentPreview'
import { AgentShell, AgentShellAgent, AgentShellBlock, AgentShellHistorySession, AgentShellProject, AgentShellSession, AgentShellConversationChange,
  AgentShellSessionMetadata, AgentShellSessionOption, AgentShellPermission, AgentShellPermissionOption, AgentShellForm,
  ConversationSubscription, ResponsError, renderDocument } from 'liblokiworkspace.so'
import { AgentViewerDeviceSubscription, AgentViewerHost } from '../AgentViewerHost'
import { DraftStore } from '../DraftStore'
import { DraftComposer } from './DraftComposer'
import { ViewerFormAction, ViewerFormValues } from '../FormValues'
import { ACCENT, ACCENT_TEXT, AppPage, BODY_SIZE, BORDER, ERROR_TEXT, META_SIZE, PAGE_BACKGROUND, PAGE_MAX_WIDTH,
  ComputerConnection, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT, SURFACE, TOUCH_SIZE, PopupMenu } from 'app_ui'

type SessionAction = 'restart' | 'clear-buffer' | 'close'
type CreationStep = 1 | 2 | 3

interface RemoteViewerSession extends ViewerSession {
  modelId: string
  modeId: string
}

const RECENT_PROJECT_COUNT: number = 5

interface ConversationNotice {
  text: string
}

interface DraftComposerPage {
  id: number
  params: string
  endpointId: string
  sessionId: string
}

function viewerPermission(permission: AgentShellPermission | null): ViewerPermission | null {
  if (!permission) return null
  return { id: permission.id, title: permission.title ?? '', toolKind: permission.tool_kind ?? '',
    options: permission.options.map((option: AgentShellPermissionOption): ViewerPermissionOption => ({
      optionId: option.option_id, kind: option.kind, label: option.label })) }
}

function viewerForm(form: AgentShellForm | null): ViewerForm | null {
  if (!form) return null
  return {
    id: form.id, message: form.message ?? '',
    fields: form.fields.map((field): ViewerFormField => ({
      key: field.key, type: field.type, title: field.title ?? field.key, description: field.description ?? '',
      required: field.required, value: field.value ?? null,
      options: field.options.map((option): ViewerFormOption => ({
        value: option.value, title: option.title, description: option.description ?? '' }))
    }))
  }
}

function viewerBlock(block: AgentShellBlock): ViewerBlock {
  return { id: block.id, kind: block.kind, title: block.title ?? '', text: block.text,
    parentId: block.parent_id ?? '', collapsed: block.collapsed,
    permission: viewerPermission(block.permission), form: viewerForm(block.form) }
}

@Entry({ routeName: 'AgentViewer' })
@Component
struct AgentViewer {
  @StorageLink('lokiAgentViewerForeground') @Watch('foregroundChanged') private foreground: boolean = true
  @StorageLink('lokiAgentSessionRequest') @Watch('applySessionRequest') private sessionRequest: string = ''
  @StorageLink('lokiDraftsRevision') @Watch('refreshDraftCount') private draftsRevision: number = 0
  @StorageLink('lokiAgentShareRequests') @Watch('openSharedDraft') private shareRequests: string[] = []
  @State private draftPages: DraftComposerPage[] = []
  @State private draftBackRequest: number = 0
  @State private showingDraftSession: boolean = false
  @State private draftCount: number = 0
  @State private composerSeed: ViewerComposerSeed = { nonce: 0, text: '' }
  @State private sessions: RemoteViewerSession[] = []
  @State private agents: ViewerAgent[] = []
  @State private conversationViews: ViewerSessionPreview[] = []
  @State private selected: string = ''
  @State private notice: ConversationNotice = { text: '' }
  @State private conversationKey: number = 0
  @State private deviceStatus: string = 'checking'
  @State private deviceReconnecting: boolean = false
  @State private deviceDetail: string = ''
  @State private attachmentPreview: ViewerAttachmentPreview | null = null
  @State private pendingAction: SessionAction | '' = ''
  @State private sessionMetadata: AgentShellSessionMetadata | undefined = undefined
  @State private metadataLoading: boolean = false
  @State private metadataError: string = ''
  @State private modelPickerOpen: boolean = false
  @State private changingModel: string = ''
  @State private modelError: string = ''
  @State private modePickerOpen: boolean = false
  @State private changingMode: string = ''
  @State private modeError: string = ''
  private readonly metadataCache: Map<string, AgentShellSessionMetadata> = new Map()
  private readonly metadataRequests: Map<string, number> = new Map()
  private metadataVersion: number = 0
  private modelChangeVersion: number = 0
  private modeChangeVersion: number = 0
  @State private creationOpen: boolean = false
  @State private creationLoading: boolean = false
  @State private creating: boolean = false
  @State private creationLoadError: string = ''
  @State private creationError: string = ''
  @State @Watch('resetCreationScroll') private creationStep: CreationStep = 1
  @State private showAllProjects: boolean = false
  @State private projects: AgentShellProject[] = []
  @State private creationAgents: ViewerAgent[] = []
  @State private history: AgentShellHistorySession[] = []
  @State private historyLoading: boolean = false
  @State private historyError: string = ''
  @State private historyCanRetry: boolean = false
  @State private selectedHistoryId: string | null = null
  @State private projectIndex: number = -1
  @State private agentIndex: number = -1
  private creationVersion: number = 0
  private historyVersion: number = 0
  private historyRequested: boolean = false
  private creationDraftSend?: (sessionId: string) => Promise<void>
  @State private creationDraftSessionId: string = ''
  private readonly creationScroller: Scroller = new Scroller()
  private pendingSessionId: string = ''
  private visible: boolean = false
  private active: boolean = false
  private lifetime: number = 0
  private agentRequestVersion: number = 0
  private agentsRequested: boolean = false
  private endpointId: string = ''
  private shell?: AgentShell
  private devices?: AgentViewerDeviceSubscription
  private readonly conversations: Map<string, ConversationSubscription> = new Map()
  private readonly conversationRanges: Map<string, 'last' | 'current'> = new Map()
  private latestConversationViews: ViewerSessionPreview[] = []
  private nextRevision: number = 0
  private draftPageVersion: number = 0

  private deviceOnline(): boolean { return this.deviceStatus === 'online' }

  onPageShow(): void {
    this.getUIContext().setKeyboardAvoidMode(KeyboardAvoidMode.RESIZE)
    this.visible = true
    this.applySessionRequest()
    this.refreshDraftCount()
    this.foregroundChanged()
    this.openSharedDraft()
  }

  private applySessionRequest(): void {
    if (!this.sessionRequest) return
    try {
      const request = JSON.parse(this.sessionRequest) as [string, number]
      this.pendingSessionId = request[0]
      if (this.sessions.some(session => session.id === this.pendingSessionId)) {
        const id = this.pendingSessionId
        this.pendingSessionId = ''
        this.select(id)
      }
    } catch (_) {
      this.pendingSessionId = ''
    } finally {
      this.sessionRequest = ''
    }
  }

  private openSharedDraft(): void {
    if (!this.visible || this.draftPages.length || this.creating || !this.shareRequests.length) return
    const params = this.shareRequests[0]
    if (this.creationOpen) this.closeSessionCreation()
    this.resetModelPicker()
    this.resetModePicker()
    this.openDraftPage(params)
    this.shareRequests = this.shareRequests.slice(1)
  }

  private refreshDraftCount(): void {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext
      this.draftCount = new DraftStore(context.filesDir).load().length
    } catch (_) {
      // 读取失败时保留上一次计数，草稿页会显示错误。
    }
  }

  onPageHide(): void {
    this.visible = false
    this.foregroundChanged()
  }

  onBackPress(): boolean {
    if (this.modelPickerOpen) {
      this.closeModelPicker()
      return true
    }
    if (this.modePickerOpen) {
      this.closeModePicker()
      return true
    }
    if (this.creationOpen) {
      this.backInCreation()
      return true
    }
    if (this.attachmentPreview) {
      this.attachmentPreview = null
      return true
    }
    if (this.showingDraftSession) {
      this.backToDraft()
      return true
    }
    if (this.draftPages.length) {
      this.draftBackRequest += 1
      return true
    }
    return false
  }

  aboutToDisappear(): void {
    this.visible = false
    this.foregroundChanged()
    this.clearConversations()
    this.shell = undefined
  }

  private foregroundChanged(): void {
    const shouldWatch = this.visible && this.foreground
    if (shouldWatch === this.active) return
    this.active = shouldWatch
    const lifetime = ++this.lifetime
    if (shouldWatch) {
      this.deviceStatus = 'checking'
      this.deviceReconnecting = false
      this.deviceDetail = ''
      this.watch(lifetime)
    } else {
      this.resetAgentRequest()
      this.devices?.cancel()
      this.devices = undefined
    }
  }

  private async watch(lifetime: number): Promise<void> {
    const host = AppStorage.get<AgentViewerHost>('lokiAgentViewerHost')
    if (!host) {
      this.notice = { text: '无法读取设备配置' }
      return
    }
    try {
      const shell = await host.openAgentShell()
      if (lifetime !== this.lifetime) return
      if (!this.shell) this.shell = shell
      const subscription = await host.watchDevice(current => {
        if (lifetime !== this.lifetime) return
        const endpointId = current?.endpointId ?? ''
        if (endpointId !== this.endpointId) {
          this.resetAgentRequest()
          this.clearConversations()
          this.closeSessionCreation()
          this.metadataCache.clear()
          this.metadataRequests.clear()
          this.resetModelPicker()
          this.resetModePicker()
          if (this.endpointId) this.pendingSessionId = ''
          this.endpointId = endpointId
          this.sessions = []
          this.agents = []
          this.selected = ''
          this.restoreMetadata()
          this.conversationKey += 1
        }
        this.deviceStatus = current?.status ?? 'no_device'
        this.deviceReconnecting = current?.reconnecting ?? false
        this.deviceDetail = current?.detail ?? ''
        if (!current || !this.deviceOnline()) {
          this.resetAgentRequest()
          if (!current || !this.selected) this.notice = { text: current ? '' : '请在设备管理中选择一台电脑' }
        } else {
          this.loadAgents(endpointId)
          this.updateSessions(current.sessions)
          this.publishConversationViews()
        }
      }, (message: string) => {
        if (lifetime === this.lifetime) {
          this.deviceStatus = 'unavailable'
          this.deviceReconnecting = false
          this.deviceDetail = message
        }
      })
      if (lifetime !== this.lifetime) {
        subscription.cancel()
        return
      }
      this.devices = subscription
    } catch (_) {
      if (lifetime === this.lifetime) {
        this.deviceStatus = 'unavailable'
        this.deviceReconnecting = false
        this.deviceDetail = '无法读取会话状态'
      }
    }
  }

  private reconnect(): void {
    AppStorage.get<AgentViewerHost>('lokiAgentViewerHost')?.reconnect(this.endpointId).catch((error: Error) => {
      this.notice = { text: error.message }
    })
  }

  private resetAgentRequest(): void {
    this.agentRequestVersion += 1
    this.agentsRequested = false
  }

  private async loadAgents(endpointId: string): Promise<void> {
    const shell = this.shell
    if (!shell || this.agentsRequested) return
    this.agentsRequested = true
    const version = this.agentRequestVersion
    try {
      const agents = await shell.listAgents(endpointId)
      if (version !== this.agentRequestVersion) return
      this.agents = agents.map((agent: AgentShellAgent): ViewerAgent => ({
        id: agent.id, name: agent.name, icon: agent.icon ?? ''
      }))
    } catch (_) {
      // 保留当前电脑上一次成功返回的列表，下次上线或回到前台时刷新。
    }
  }

  private updateSessions(sessions: AgentShellSession[] | null): void {
    if (sessions === null) {
      if (this.deviceOnline() && !this.selected) this.notice = { text: '尚未收到会话状态' }
      return
    }
    const live = new Set<string>(sessions.map(session => session.id))
    this.metadataCache.forEach((_value, id) => {
      if (!live.has(id)) this.metadataCache.delete(id)
    })
    this.metadataRequests.forEach((_value, id) => {
      if (!live.has(id)) this.metadataRequests.delete(id)
    })
    for (const session of sessions) {
      if (session.phase === 'starting' && this.sessions.some(item => item.id === session.id && item.phase !== 'starting')) {
        this.invalidateMetadata(session.id)
      }
    }
    this.sessions = sessions.map((session, index): RemoteViewerSession => ({
      id: session.id, agentId: session.agent_id ?? '', title: session.title || '会话 ' + (index + 1),
      phase: session.phase, modelId: session.current_model_id ?? '',
      modelName: session.current_model_name || session.current_model_id || '',
      modeId: session.current_mode?.id ?? '',
      modeName: session.current_mode?.name || session.current_mode?.id || ''
    }))
    this.applyConfirmedModel()
    this.applyConfirmedMode()
    this.conversations.forEach((subscription, id) => {
      if (!live.has(id) && id !== this.pendingSessionId) {
        subscription.cancel()
        this.conversations.delete(id)
        this.conversationRanges.delete(id)
      }
    })
    if (this.latestConversationViews.some(view => !live.has(view.sessionId) && view.sessionId !== this.pendingSessionId)) {
      this.latestConversationViews = this.latestConversationViews.filter(view =>
        live.has(view.sessionId) || view.sessionId === this.pendingSessionId)
    }
    if (this.pendingSessionId && live.has(this.pendingSessionId)) {
      const id = this.pendingSessionId
      this.pendingSessionId = ''
      this.select(id)
    } else if (this.showingDraftSession && this.pendingSessionId === this.selected && this.selected) {
      return
    } else if (this.sessions.length === 0) {
      if (this.selected) this.conversationKey += 1
      this.selected = ''
      this.resetModelPicker()
      this.resetModePicker()
      this.restoreMetadata()
      this.notice = { text: '电脑上暂无打开的会话' }
    } else if (!this.sessions.some(session => session.id === this.selected)) {
      const first = this.sessions.find(session => session.phase === 'running' || session.phase === 'waiting_input')
        ?? this.sessions[0]
      this.select(first.id)
    }
    const active = this.sessions.find(item => item.id === this.selected)
    if (active && (active.phase === 'running' || active.phase === 'waiting_input') &&
        this.conversationRanges.get(active.id) === 'last') {
      this.conversations.get(active.id)?.cancel()
      this.conversations.delete(active.id)
      this.conversationRanges.delete(active.id)
      this.registerConversation(active.id, 'current')
    }
  }

  private clearConversations(): void {
    this.conversations.forEach(subscription => subscription.cancel())
    this.conversations.clear()
    this.conversationRanges.clear()
    this.latestConversationViews = []
    this.conversationViews = []
  }

  private select(sessionId: string): void {
    if (this.selected === sessionId) return
    this.selected = sessionId
    this.notice = { text: '' }
    this.resetModelPicker()
    this.resetModePicker()
    this.restoreMetadata()
    this.conversationKey += 1
    const session = this.sessions.find(item => item.id === sessionId)
    const range: 'last' | 'current' = session &&
      (session.phase === 'running' || session.phase === 'waiting_input') ? 'current' : 'last'
    this.registerConversation(sessionId, range)
  }

  private restoreMetadata(): void {
    this.sessionMetadata = this.metadataCache.get(this.selected)
    this.metadataLoading = this.metadataRequests.has(this.selected)
    this.metadataError = ''
  }

  private invalidateMetadata(session: string): void {
    this.metadataCache.delete(session)
    this.metadataRequests.delete(session)
    if (session === this.selected) this.restoreMetadata()
  }

  private loadSessionMetadata(refresh: boolean = false): void {
    const shell = this.shell
    const session = this.selected
    if (!session || (!refresh && (this.metadataCache.has(session) || this.metadataRequests.has(session)))) return
    if (!shell || (!refresh && !this.deviceOnline())) {
      this.metadataError = '电脑未连接'
      return
    }
    const version = ++this.metadataVersion
    this.metadataRequests.set(session, version)
    this.metadataLoading = true
    this.metadataError = ''
    const success = (value: AgentShellSessionMetadata): void => {
      if (this.metadataRequests.get(session) !== version) return
      this.metadataRequests.delete(session)
      this.metadataCache.set(session, value)
      if (session === this.selected) this.restoreMetadata()
    }
    const failure = (message: string): void => {
      if (this.metadataRequests.get(session) !== version) return
      this.metadataRequests.delete(session)
      if (session === this.selected) {
        this.metadataLoading = false
        this.metadataError = message
      }
    }
    try {
      shell.sessionMetadata(this.endpointId, session, success, (error: ResponsError) => { failure(error.message) })
    } catch (_) {
      failure('无法读取会话元数据')
    }
  }

  private commandState(): ViewerCommandState {
    return { commands: this.sessionMetadata?.commands, loading: this.metadataLoading, error: this.metadataError }
  }

  private currentModelId(): string {
    return this.sessions.find(session => session.id === this.selected)?.modelId ?? ''
  }

  private currentModeId(): string {
    return this.sessions.find(session => session.id === this.selected)?.modeId ?? ''
  }

  private openModelPicker(): void {
    if (!this.selected) return
    this.getUIContext().getFocusController().clearFocus()
    this.modelError = ''
    this.modelPickerOpen = true
    this.loadSessionMetadata()
  }

  private resetModelPicker(): void {
    this.modelChangeVersion += 1
    this.modelPickerOpen = false
    this.changingModel = ''
    this.modelError = ''
  }

  private closeModelPicker(): void {
    if (!this.changingModel) this.resetModelPicker()
  }

  private applyConfirmedModel(): void {
    const pending = this.changingModel
    if (!pending || this.currentModelId() !== pending) return
    this.resetModelPicker()
  }

  private openModePicker(): void {
    if (!this.selected) return
    this.getUIContext().getFocusController().clearFocus()
    this.modeError = ''
    this.modePickerOpen = true
    this.loadSessionMetadata()
  }

  private resetModePicker(): void {
    this.modeChangeVersion += 1
    this.modePickerOpen = false
    this.changingMode = ''
    this.modeError = ''
  }

  private closeModePicker(): void {
    if (!this.changingMode) this.resetModePicker()
  }

  private applyConfirmedMode(): void {
    const pending = this.changingMode
    if (!pending || this.currentModeId() !== pending) return
    this.resetModePicker()
  }

  private changeMode(mode: AgentShellSessionOption): void {
    const shell = this.shell
    const session = this.selected
    if (!shell || !session || !this.deviceOnline() || this.changingMode ||
      mode.id === this.currentModeId()) return
    const version = ++this.modeChangeVersion
    this.changingMode = mode.id
    this.modeError = ''
    try {
      shell.setSessionMode(this.endpointId, session, mode.id, () => {}, (error: ResponsError) => {
        if (version !== this.modeChangeVersion) return
        this.changingMode = ''
        this.modeError = error.message
        if (error.outcome === 'unknown' || (error.kind === 'services' &&
          (error.code === 'agent-shell-mode-outcome-unknown' || error.code === 'agent-shell-mode-not-found'))) {
          this.loadSessionMetadata(true)
        }
      })
    } catch (_) {
      this.changingMode = ''
      this.modeError = '无法设置模式'
    }
  }

  private changeModel(model: AgentShellSessionOption): void {
    const shell = this.shell
    const session = this.selected
    if (!shell || !session || !this.deviceOnline() || this.changingModel ||
      model.id === this.currentModelId()) return
    const version = ++this.modelChangeVersion
    this.changingModel = model.id
    this.modelError = ''
    try {
      shell.setSessionModel(this.endpointId, session, model.id, () => {}, (error: ResponsError) => {
        if (version !== this.modelChangeVersion) return
        this.changingModel = ''
        this.modelError = error.message
        if (error.outcome === 'unknown' || (error.kind === 'services' &&
          (error.code === 'agent-shell-model-outcome-unknown' || error.code === 'agent-shell-model-not-found'))) {
          this.loadSessionMetadata(true)
        }
      })
    } catch (_) {
      this.changingModel = ''
      this.modelError = '无法设置模型'
    }
  }

  private async submit(text: string): Promise<string> {
    const shell = this.shell
    const sessionId = this.selected
    if (!sessionId) return '请先选择会话'
    if (!shell) return '无法连接电脑'
    try {
      const error = await shell.sendMessage(sessionId, text)
      return error?.message ?? ''
    } catch (_) {
      return '无法发送消息'
    }
  }

  private async respondPermission(permissionId: string, optionId: string): Promise<string> {
    const shell = this.shell
    const sessionId = this.selected
    if (!sessionId) return '请先选择会话'
    if (!shell) return '无法连接电脑'
    try {
      const error = await shell.respondPermission(sessionId, permissionId, optionId)
      return error?.message ?? ''
    } catch (_) {
      return '无法提交回应'
    }
  }

  private async respondForm(formId: string, action: ViewerFormAction, values: ViewerFormValues): Promise<string> {
    const shell = this.shell
    if (!shell || !this.selected) return '无法连接电脑'
    try {
      const error = await shell.respondForm(this.selected, formId, action, values)
      return error?.message ?? ''
    } catch (_) {
      return '无法提交表单'
    }
  }

  private async performSessionAction(action: SessionAction): Promise<void> {
    const shell = this.shell
    const session = this.selected
    if (!shell || !session || !this.deviceOnline() || this.pendingAction) return
    const endpoint = this.endpointId
    this.pendingAction = action
    let message: string
    try {
      switch (action) {
        case 'restart':
          const error = await shell.restartSession(session)
          message = error?.message ?? '已请求重启会话'
          break
        case 'clear-buffer':
          message = (await shell.clearBuffer(session))?.message ?? '已清空缓冲区'
          break
        case 'close':
          message = (await shell.closeSession(session))?.message ?? '会话已关闭'
          break
      }
    } catch (_) {
      message = '无法执行会话操作'
    } finally {
      this.pendingAction = ''
    }
    if (this.visible && endpoint === this.endpointId && (session === this.selected || action === 'close')) {
      try { this.getUIContext().getPromptAction().showToast({ message }) }
      catch (_) { console.error('无法显示会话操作结果') }
    }
  }

  private closeSessionCreation(): void {
    this.creationVersion += 1
    this.creationOpen = false
    this.creating = false
    this.creationDraftSend = undefined
    this.creationDraftSessionId = ''
  }

  private backInCreation(): void {
    if (this.creating) return
    this.creationError = ''
    if (this.creationDraftSessionId) {
      this.closeSessionCreation()
    } else if (this.creationStep === 3) {
      this.creationStep = 2
    } else if (this.creationStep === 2) {
      this.creationStep = 1
    } else {
      this.closeSessionCreation()
      this.openSharedDraft()
    }
  }

  private editCreationStep(step: CreationStep): void {
    if (this.creating || this.creationDraftSessionId || step >= this.creationStep) return
    this.creationError = ''
    this.creationStep = step
  }

  private resetHistory(): void {
    this.historyVersion += 1
    this.historyRequested = false
    this.historyLoading = false
    this.historyError = ''
    this.historyCanRetry = false
    this.selectedHistoryId = null
    this.history = []
  }

  private resetCreationScroll(): void {
    if (this.creationOpen) this.creationScroller.scrollEdge(Edge.Top)
  }

  private async openSessionCreation(): Promise<void> {
    const shell = this.shell
    if (!shell || !this.deviceOnline() || this.creating) return
    const endpoint = this.endpointId
    const version = ++this.creationVersion
    this.creationLoadError = ''
    this.creationError = ''
    this.creationStep = 1
    this.showAllProjects = false
    this.projectIndex = -1
    this.agentIndex = -1
    this.resetHistory()
    this.creationLoading = true
    this.getUIContext().getFocusController().clearFocus()
    this.creationOpen = true
    try {
      const projects = new Promise<AgentShellProject[]>((resolve, reject) => {
        shell.listProjects(endpoint, resolve, (error: ResponsError) => { reject(error) })
      })
      const result = await Promise.all([projects, shell.listAgents(endpoint)])
      if (version !== this.creationVersion) return
      this.projects = result[0]
      this.creationAgents = result[1].map((agent: AgentShellAgent): ViewerAgent => ({
        id: agent.id, name: agent.name, icon: agent.icon ?? ''
      }))
      this.agents = this.creationAgents
    } catch (_) {
      if (version === this.creationVersion) this.creationLoadError = '无法读取项目与 Agent'
    } finally {
      if (version === this.creationVersion) this.creationLoading = false
    }
  }

  private loadHistory(): void {
    const shell = this.shell
    const project = this.projects[this.projectIndex]
    const agent = this.creationAgents[this.agentIndex]
    if (!shell || !project || !agent || !this.deviceOnline()) return
    const version = ++this.historyVersion
    const creation = this.creationVersion
    this.historyRequested = true
    this.historyError = ''
    this.historyCanRetry = false
    this.historyLoading = true
    try {
      shell.listHistory(this.endpointId, project.id, agent.id, (sessions: AgentShellHistorySession[]) => {
        if (version !== this.historyVersion || creation !== this.creationVersion) return
        this.history = sessions
        this.historyLoading = false
      }, (error: ResponsError) => {
        if (version !== this.historyVersion || creation !== this.creationVersion) return
        this.historyError = error.message
        this.historyCanRetry = error.kind !== 'services' || error.code !== 'agent-shell-history-unsupported'
        this.historyLoading = false
      })
    } catch (_) {
      this.historyError = '无法读取历史会话'
      this.historyCanRetry = true
      this.historyLoading = false
    }
  }

  private async createSession(historyId: string | null): Promise<void> {
    const shell = this.shell
    const project = this.projects[this.projectIndex]
    const agent = this.creationAgents[this.agentIndex]
    if (!shell || !project || !agent || !this.deviceOnline() || this.creating) return
    const version = this.creationVersion
    const endpointId = this.endpointId
    const send = this.creationDraftSend
    this.creating = true
    this.creationError = ''
    try {
      const id = this.creationDraftSessionId || await new Promise<string>((resolve, reject) => {
        shell.createSession(endpointId, project.id, agent.id, historyId, resolve, (error: ResponsError) => {
          reject(new Error(error.outcome === 'unknown' ? '操作结果未知，请先在会话列表中确认' : error.message))
        })
      })
      if (version !== this.creationVersion) return
      if (send) {
        this.creationDraftSessionId = id
        await send(id)
        return
      }
      this.closeSessionCreation()
      if (this.sessions.some(session => session.id === id)) {
        this.pendingSessionId = ''
        this.select(id)
      } else {
        this.pendingSessionId = id
      }
      this.openSharedDraft()
    } catch (error) {
      if (version === this.creationVersion) {
        this.creationError = error instanceof Error ? error.message : '无法开启会话'
      }
    } finally {
      if (version === this.creationVersion) this.creating = false
    }
  }

  private historyDate(value: string): string {
    const date = new Date(value)
    return Number.isNaN(date.getTime()) ? value : date.toLocaleString('zh-CN')
  }

  @Builder
  private choiceCheck() {
    SymbolGlyph($r('sys.symbol.checkmark')).fontSize(16).fontColor([ACCENT]).accessibilityLevel('no')
  }

  @Builder
  private historyRow(session: AgentShellHistorySession) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 10 }) {
        Column({ space: 2 }) {
          Text(session.title?.trim() || session.id).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
            .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
          if (session.updated_at) {
            Text(this.historyDate(session.updated_at)).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          }
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        if (this.selectedHistoryId === session.id) {
          this.choiceCheck()
        }
      }.width('100%').padding({ top: 8, bottom: 8 })
    }.width('100%').constraintSize({ minHeight: TOUCH_SIZE }).padding(0)
      .backgroundColor(Color.Transparent)
      .accessibilitySelected(this.selectedHistoryId === session.id)
      .enabled(!this.creating).onClick(() => { this.selectedHistoryId = session.id; this.creationError = '' })
  }

  @Builder
  private projectRow(project: AgentShellProject, index: number) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 10 }) {
        Column({ space: 2 }) {
          Text(project.name).fontSize(BODY_SIZE).fontWeight(FontWeight.Medium)
            .fontColor(this.projectIndex === index ? ACCENT : PRIMARY_TEXT)
          if (project.path) {
            Text(project.path).fontSize(META_SIZE).fontColor(SECONDARY_TEXT).wordBreak(WordBreak.BREAK_ALL)
          }
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        if (this.projectIndex === index) {
          this.choiceCheck()
        }
      }.width('100%').padding({ top: 8, bottom: 8 })
    }.width('100%').constraintSize({ minHeight: TOUCH_SIZE }).padding(0)
      .backgroundColor(Color.Transparent)
      .accessibilityText(project.path ? `${project.name}，${project.path}` : project.name)
      .accessibilitySelected(this.projectIndex === index)
      .enabled(this.deviceOnline())
      .onClick(() => {
        if (this.creationStep !== 1 || !this.deviceOnline()) return
        if (this.projectIndex !== index) {
          this.projectIndex = index
          this.resetHistory()
        }
        this.creationStep = 2
      })
  }

  @Builder
  private agentRow(agent: ViewerAgent, index: number) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 10 }) {
        AgentAvatar({ name: agent.name, source: agent.icon })
        Text(agent.name).fontSize(BODY_SIZE).fontColor(this.agentIndex === index ? ACCENT : PRIMARY_TEXT).layoutWeight(1)
        if (this.agentIndex === index) {
          this.choiceCheck()
        }
      }.width('100%')
    }.width('100%').constraintSize({ minHeight: TOUCH_SIZE }).padding(0)
      .backgroundColor(Color.Transparent).accessibilitySelected(this.agentIndex === index)
      .enabled(this.deviceOnline())
      .onClick(() => {
        if (this.creationStep !== 2 || !this.deviceOnline()) return
        if (this.agentIndex !== index) {
          this.agentIndex = index
          this.resetHistory()
        }
        this.creationStep = 3
        if (!this.historyRequested) this.loadHistory()
      })
  }

  @Builder
  private projectChoices() {
    Row() {
      Text(this.showAllProjects ? '全部项目' : '最近项目').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).layoutWeight(1)
      if (this.projects.length > RECENT_PROJECT_COUNT) {
        Button(this.showAllProjects ? '仅看最近' : '查看全部', { type: ButtonType.Normal })
          .height(TOUCH_SIZE).padding({ left: 10, right: 0 }).fontSize(BODY_SIZE)
          .fontColor(ACCENT).backgroundColor(Color.Transparent)
          .onClick(() => { this.showAllProjects = !this.showAllProjects })
      }
    }.width('100%').constraintSize({ minHeight: 28 })
    ForEach(this.showAllProjects ? this.projects : this.projects.slice(0, RECENT_PROJECT_COUNT),
      (project: AgentShellProject, index: number) => { this.projectRow(project, index) },
      (project: AgentShellProject) => project.id)
    if (!this.showAllProjects && this.projectIndex >= RECENT_PROJECT_COUNT) {
      this.projectRow(this.projects[this.projectIndex], this.projectIndex)
    }
  }

  @Builder
  private creationStepNumber(step: CreationStep) {
    Text(`${step}`).fontSize(META_SIZE).fontWeight(FontWeight.Medium).textAlign(TextAlign.Center)
      .width(24).height(24).borderRadius(12).flexShrink(0)
      .fontColor(this.creationStep === step ? ACCENT_TEXT : this.creationStep > step ? ACCENT : SECONDARY_TEXT)
      .backgroundColor(this.creationStep === step ? ACCENT : PAGE_BACKGROUND)
      .border({ width: 1, color: this.creationStep === step ? ACCENT : BORDER })
      .accessibilityLevel('no')
  }

  @Builder
  private creationGuide(step: CreationStep) {
    Column() {
      if (step === 1) {
        Blank().height(24)
      }
      if (step === 3) {
        Row().width(1).height(24).backgroundColor(BORDER)
      } else {
        Row().width(1).layoutWeight(1).backgroundColor(BORDER)
      }
    }.width(24).height('100%').alignItems(HorizontalAlign.Center)
  }

  @Builder
  private completedCreationStep(step: CreationStep, label: string, value: string, detail: string = '') {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 10 }) {
        this.creationStepNumber(step)
        Column({ space: 3 }) {
          Text(label).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          Text(value).fontSize(BODY_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          if (detail) {
            Text(detail).fontSize(META_SIZE).fontColor(SECONDARY_TEXT).wordBreak(WordBreak.BREAK_ALL)
          }
        }.layoutWeight(1).alignItems(HorizontalAlign.Start)
        Text('修改').fontSize(META_SIZE).fontColor(ACCENT).flexShrink(0)
      }.width('100%').alignItems(VerticalAlign.Top).padding({ top: 12, bottom: 14 })
    }.width('100%').constraintSize({ minHeight: 48 }).padding(0)
      .backgroundColor(Color.Transparent).background(this.creationGuide(step), { align: Alignment.TopStart })
      .enabled(!this.creating)
      .accessibilityText(`第 ${step} 步，${label}，${value}${detail ? `，${detail}` : ''}，修改`)
      .onClick(() => { this.editCreationStep(step) })
  }

  @Builder
  private pendingCreationStep(step: CreationStep, label: string) {
    Row({ space: 10 }) {
      this.creationStepNumber(step)
      Text(label).fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
    }.width('100%').padding({ top: 12, bottom: 12 })
      .background(this.creationGuide(step), { align: Alignment.TopStart })
      .accessibilityText(`第 ${step} 步，${label}`)
  }

  @Builder
  private sessionChoices() {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 10 }) {
        SymbolGlyph($r('sys.symbol.plus')).fontSize(18).fontColor([ACCENT]).accessibilityLevel('no')
        Text('新会话').fontSize(BODY_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT).layoutWeight(1)
        if (this.selectedHistoryId === null) {
          this.choiceCheck()
        }
      }.width('100%')
    }.width('100%').height(TOUCH_SIZE).padding(0).backgroundColor(Color.Transparent)
      .accessibilitySelected(this.selectedHistoryId === null).enabled(!this.creating)
      .onClick(() => { this.selectedHistoryId = null; this.creationError = '' })

    Text('历史会话').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).margin({ top: 14, bottom: 2 })
    if (this.historyLoading) {
      Text('正在读取历史会话…').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).width('100%')
    } else if (this.historyError) {
      Text(this.historyError).fontSize(BODY_SIZE).fontColor(this.historyCanRetry ? ERROR_TEXT : SECONDARY_TEXT)
        .width('100%')
      if (this.historyCanRetry) {
        Button('重试', { type: ButtonType.Normal }).height(TOUCH_SIZE).fontColor(ACCENT)
          .backgroundColor(SURFACE).enabled(this.deviceOnline() && !this.creating).onClick(() => { this.loadHistory() })
      }
    } else if (!this.history.length) {
      Text('所选项目暂无可恢复的历史会话').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).width('100%')
    } else {
      ForEach(this.history, (session: AgentShellHistorySession) => { this.historyRow(session) },
        (session: AgentShellHistorySession) => session.id)
    }
  }

  @Builder
  private currentCreationStep(step: CreationStep, label: string) {
    Column() {
      Row({ space: 10 }) {
        this.creationStepNumber(step)
        Text(label).fontSize(22).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
      }.width('100%').constraintSize({ minHeight: 24 }).alignItems(VerticalAlign.Top)

      Column({ space: 4 }) {
        if (this.creationLoading) {
          Text('正在读取项目与 Agent…').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
        } else if (this.creationLoadError) {
          Text(this.creationLoadError).fontSize(BODY_SIZE).fontColor(ERROR_TEXT)
          Button('重新读取', { type: ButtonType.Normal }).height(TOUCH_SIZE).fontColor(ACCENT)
            .backgroundColor(SURFACE).enabled(this.deviceOnline()).onClick(() => { this.openSessionCreation() })
        } else if (step === 1) {
          if (this.projects.length) {
            this.projectChoices()
          } else {
            Text('电脑上暂无包含 .agent-shell 目录的项目').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
          }
        } else if (step === 2) {
          if (this.creationAgents.length) {
            ForEach(this.creationAgents, (agent: ViewerAgent, index: number) => { this.agentRow(agent, index) },
              (agent: ViewerAgent) => agent.id)
          } else {
            Text('电脑上暂无可用的 Agent').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
          }
        } else {
          this.sessionChoices()
        }
      }.width('100%').alignItems(HorizontalAlign.Start).padding({ left: 34, top: 8 })
    }.width('100%').padding({ top: 12, bottom: 14 })
      .background(this.creationGuide(step), { align: Alignment.TopStart })
  }

  @Builder
  private creationContent() {
    Column() {
      if (this.creationStep > 1) {
        Column() {
          this.completedCreationStep(1, '项目', this.projects[this.projectIndex]?.name ?? '',
            this.projects[this.projectIndex]?.path ?? '')
          if (this.creationStep === 3) {
            this.completedCreationStep(2, 'Agent', this.creationAgents[this.agentIndex]?.name ?? '')
          }
        }.width('100%').padding({ left: 16, right: 16, top: 6 })
      }

      Scroll(this.creationScroller) {
        Column() {
          if (this.creationStep === 1) {
            this.currentCreationStep(1, '选择项目')
            this.pendingCreationStep(2, '选择 Agent')
            this.pendingCreationStep(3, '选择会话')
          } else if (this.creationStep === 2) {
            this.currentCreationStep(2, '选择 Agent')
            this.pendingCreationStep(3, '选择会话')
          } else {
            this.currentCreationStep(3, '选择会话')
          }
        }.width('100%').padding({ left: 16, right: 16, top: this.creationStep === 1 ? 6 : 0, bottom: 16 })
      }.layoutWeight(1).width('100%').align(Alignment.Top).scrollBar(BarState.Auto)

      if (this.creationStep === 3 || this.creationError) {
        Column({ space: 8 }) {
          if (this.creationError) {
            Text(this.creationError).fontSize(BODY_SIZE).fontColor(ERROR_TEXT).width('100%')
          }
          if (this.creationStep === 3) {
            Button(this.creationActionLabel(), { type: ButtonType.Normal }).height(48).width('100%')
              .fontColor(ACCENT_TEXT).fontWeight(FontWeight.Medium).backgroundColor(ACCENT).borderRadius(PANEL_RADIUS)
              .enabled(this.deviceOnline() && !this.creating)
              .onClick(() => {
                if (this.creationStep === 3) this.createSession(this.selectedHistoryId)
              })
          }
        }.width('100%').padding({ left: 16, right: 16, top: 10, bottom: 16 })
      }
    }.layoutWeight(1).width('100%').constraintSize({ maxWidth: PAGE_MAX_WIDTH })
  }

  private creationActionLabel(): string {
    if (this.creationDraftSend) {
      if (this.creationDraftSessionId) return this.creating ? '发送中…' : '重试发送'
      return this.creating ? '正在开启会话…' : this.selectedHistoryId === null ? '创建并发送' : '恢复并发送'
    }
    if (this.selectedHistoryId === null) {
      return this.creating ? '正在创建…' : '开启会话'
    }
    return this.creating ? '正在恢复…' : '恢复会话'
  }

  @Builder
  private connectionAction() {
    ComputerConnection({ status: this.deviceStatus, reconnecting: this.deviceReconnecting,
      detail: this.deviceDetail, interactive: this.foreground, announceErrors: false,
      onReconnect: () => { this.reconnect() } })
  }

  @Builder
  private creationPage() {
    AppPage({ title: '开启会话', onBack: () => { this.backInCreation() }, titleLeading: () => { this.connectionAction() },
      content: () => { this.creationContent() } })
  }

  @Builder
  private modelPickerContent() {
    Scroll() {
      Column({ space: 8 }) {
        if (this.modelError) {
          Text(this.modelError).fontSize(BODY_SIZE).fontColor(ERROR_TEXT).width('100%')
        }
        if (this.metadataLoading) {
          Text('正在读取模型…').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
        } else if (!this.sessionMetadata) {
          if (this.metadataError) {
            Text(this.metadataError).fontSize(BODY_SIZE).fontColor(ERROR_TEXT)
          }
          Button(this.modelError ? '刷新模型列表' : '重试', { type: ButtonType.Normal }).height(TOUCH_SIZE)
            .backgroundColor(SURFACE).fontColor(ACCENT).enabled(this.deviceOnline())
            .onClick(() => { this.modelError = ''; this.loadSessionMetadata() })
        } else if (!this.sessionMetadata.models.length) {
          Text('当前会话没有可选模型').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
        } else {
          ForEach(this.sessionMetadata.models, (model: AgentShellSessionOption) => {
            Button({ type: ButtonType.Normal }) {
              Row({ space: 10 }) {
                Column({ space: 3 }) {
                  Text(model.name).fontSize(BODY_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
                  if (model.description) {
                    Text(model.description).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                  }
                }.layoutWeight(1).alignItems(HorizontalAlign.Start)
                if (this.changingModel === model.id) {
                  Text('正在设置…').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                } else if (this.currentModelId() === model.id) {
                  this.choiceCheck()
                }
              }.width('100%')
            }.width('100%').constraintSize({ minHeight: 52 }).padding({ top: 8, bottom: 8, left: 14, right: 14 })
              .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS)
              .accessibilitySelected(this.currentModelId() === model.id)
              .enabled(this.deviceOnline() && !this.changingModel)
              .onClick(() => {
                if (this.currentModelId() === model.id) this.closeModelPicker()
                else this.changeModel(model)
              })
          }, (model: AgentShellSessionOption) => model.id)
        }
      }.width('100%').alignItems(HorizontalAlign.Start).padding(16)
    }.width('100%').layoutWeight(1).constraintSize({ maxWidth: PAGE_MAX_WIDTH }).align(Alignment.Top)
  }

  @Builder
  private modelPickerPage() {
    AppPage({ title: '模型', onBack: () => { this.closeModelPicker() }, titleLeading: () => { this.connectionAction() },
      content: () => { this.modelPickerContent() } })
  }

  @Builder
  private modePickerContent() {
    Scroll() {
      Column({ space: 8 }) {
        if (this.modeError) {
          Text(this.modeError).fontSize(BODY_SIZE).fontColor(ERROR_TEXT).width('100%')
        }
        if (this.metadataLoading) {
          Text('正在读取模式…').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
        } else if (!this.sessionMetadata) {
          if (this.metadataError) {
            Text(this.metadataError).fontSize(BODY_SIZE).fontColor(ERROR_TEXT)
          }
          Button(this.modeError ? '刷新模式列表' : '重试', { type: ButtonType.Normal }).height(TOUCH_SIZE)
            .backgroundColor(SURFACE).fontColor(ACCENT).enabled(this.deviceOnline())
            .onClick(() => { this.modeError = ''; this.loadSessionMetadata() })
        } else if (!this.sessionMetadata.modes.length) {
          Text('当前会话没有可选模式').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
        } else {
          ForEach(this.sessionMetadata.modes, (mode: AgentShellSessionOption) => {
            Button({ type: ButtonType.Normal }) {
              Row({ space: 10 }) {
                Column({ space: 3 }) {
                  Text(mode.name).fontSize(BODY_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
                  if (mode.description) {
                    Text(mode.description).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                  }
                }.layoutWeight(1).alignItems(HorizontalAlign.Start)
                if (this.changingMode === mode.id) {
                  Text('正在设置…').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                } else if (this.currentModeId() === mode.id) {
                  this.choiceCheck()
                }
              }.width('100%')
            }.width('100%').constraintSize({ minHeight: 52 }).padding({ top: 8, bottom: 8, left: 14, right: 14 })
              .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS)
              .accessibilitySelected(this.currentModeId() === mode.id)
              .enabled(this.deviceOnline() && !this.changingMode)
              .onClick(() => {
                if (this.currentModeId() === mode.id) this.closeModePicker()
                else this.changeMode(mode)
              })
          }, (mode: AgentShellSessionOption) => mode.id)
        }
      }.width('100%').alignItems(HorizontalAlign.Start).padding(16)
    }.width('100%').layoutWeight(1).constraintSize({ maxWidth: PAGE_MAX_WIDTH }).align(Alignment.Top)
  }

  @Builder
  private modePickerPage() {
    AppPage({ title: '模式', onBack: () => { this.closeModePicker() }, titleLeading: () => { this.connectionAction() },
      content: () => { this.modePickerContent() } })
  }
  private openDraftComposer(seed: string): void {
    if (this.draftPages.length) return
    const session = this.sessions.find(item => item.id === this.selected)
    this.openDraftPage(JSON.stringify({
      'mode': 'session', 'endpointId': this.endpointId, 'sessionId': this.selected,
      'sessionTitle': session?.title ?? '', 'text': seed
    } as Record<string, string>))
  }

  private openDraftPage(params: string): void {
    this.getUIContext().getFocusController().clearFocus()
    this.attachmentPreview = null
    const page: DraftComposerPage = { id: ++this.draftPageVersion, params,
      endpointId: this.endpointId, sessionId: this.selected }
    this.draftPages = [page]
  }

  private closeDraftPage(page: DraftComposerPage, text?: string): void {
    if (text !== undefined && page.endpointId === this.endpointId && page.sessionId === this.selected) {
      this.composerSeed = { nonce: this.composerSeed.nonce + 1, text }
    }
    this.draftPages = []
    this.refreshDraftCount()
    this.openSharedDraft()
  }

  private createSessionForDraft(endpointId: string, send: (id: string) => Promise<void>): boolean {
    if (!this.shell || !this.deviceOnline() || this.endpointId !== endpointId) return false
    this.creationDraftSend = send
    void this.openSessionCreation()
    return true
  }

  private showDraftSession(sessionId: string): void {
    if (this.creationOpen) this.closeSessionCreation()
    this.pendingSessionId = this.sessions.some(session => session.id === sessionId) ? '' : sessionId
    this.select(sessionId)
    this.showingDraftSession = true
  }

  private backToDraft(): void {
    this.getUIContext().getFocusController().clearFocus()
    this.showingDraftSession = false
    this.pendingSessionId = ''
    const page = this.draftPages[0]
    if (page && page.endpointId === this.endpointId && this.sessions.some(session => session.id === page.sessionId)) {
      this.select(page.sessionId)
    }
  }

  @Builder
  private sessionMenu() {
    PopupMenu({
      accessibilityLabel: '更多',
      items: [{
        id: 'new-session', label: '新建', icon: $r('sys.symbol.plus'),
        enabled: this.deviceOnline() && !this.creating,
        action: () => { this.openSessionCreation() }
      }, {
        id: 'restart-session', label: '重启',
        icon: $r('sys.symbol.arrow_clockwise'), enabled: this.deviceOnline() && !!this.selected && !this.pendingAction,
        action: () => { this.performSessionAction('restart') }
      }, {
        id: 'clear-buffer', label: '清除',
        icon: $r('sys.symbol.trash'), enabled: this.deviceOnline() && !!this.selected && !this.pendingAction,
        action: () => { this.performSessionAction('clear-buffer') }
      }, {
        id: 'close-session', label: '关闭',
        icon: $r('sys.symbol.xmark'), enabled: this.deviceOnline() && !!this.selected && !this.pendingAction,
        action: () => { this.performSessionAction('close') }
      }],
      trigger: () => { this.moreIcon() }
    })
  }

  @Builder
  private moreIcon() {
    Row({ space: 3 }) {
      Circle().width(3).height(3).fill(ACCENT)
      Circle().width(3).height(3).fill(ACCENT)
      Circle().width(3).height(3).fill(ACCENT)
    }.accessibilityLevel('no')
  }

  private readAttachment(source: string, session: string = this.selected): Promise<ViewerAttachment> {
    const directory = AppStorage.get<string>('lokiAgentAttachmentCache')
    const shell = this.shell
    const endpoint = AppStorage.get<AgentViewerHost>('lokiAgentViewerHost')?.selectedEndpointId()
    if (!directory || !shell || !session || !endpoint || endpoint !== this.endpointId) {
      return Promise.reject(new Error('无法读取当前会话的附件'))
    }
    return shell.cacheAttachment(directory, session, source)
  }

  private registerConversation(session: string, range: 'last' | 'current' = 'last'): void {
    const shell = this.shell
    if (!shell || this.conversations.has(session)) return
    try {
      const subscription = shell.registerConversation(session, (change: AgentShellConversationChange) => {
        if (this.conversations.get(session) === subscription) this.applyConversationChange(session, change)
      }, range)
      this.conversations.set(session, subscription)
      this.conversationRanges.set(session, range)
    } catch (_) {
      this.notice = { text: '无法打开会话' }
    }
  }

  private applyConversationChange(session: string, change: AgentShellConversationChange): void {
    const previous = this.latestConversationViews.find(view => view.sessionId === session)
    let blocks = previous?.blocks ?? []
    if (change.splices.length) {
      blocks = blocks.slice()
      for (const splice of change.splices) {
        blocks.splice(splice.index, splice.delete_count, ...splice.blocks.map(viewerBlock))
      }
    }

    let notice = ''
    switch (change.phase) {
      case 'ready':
        if (!blocks.length) notice = '暂无会话内容'
        break
      case 'closed': {
        this.invalidateMetadata(session)
        if (this.selected === session) {
          this.resetModelPicker()
          this.resetModePicker()
        }
        const directory = AppStorage.get<string>('lokiAgentAttachmentCache')
        if (directory) {
          this.shell?.clearSessionAttachments(directory, this.endpointId, session).catch(() => {})
        }
        notice = '会话已关闭'
        break
      }
      case 'error':
        notice = change.message || '无法读取会话'
        break
      default:
        break
    }
    const view: ViewerSessionPreview = {
      sessionId: session, blocks, notice, revision: change.splices.length ? ++this.nextRevision : previous?.revision ?? 0
    }
    if (previous && previous.revision === view.revision && previous.notice === notice) return
    this.latestConversationViews = previous ?
      this.latestConversationViews.map(item => item.sessionId === session ? view : item) :
      [...this.latestConversationViews, view]
    this.publishConversationViews()
  }

  private publishConversationViews(): void {
    // 连接状态先经 Application 确认。等待期间仍按顺序应用正文增量。
    if (this.active && this.deviceOnline()) this.conversationViews = this.latestConversationViews
  }

  build() {
    Stack() {
      Column()
        .width('100%').height('100%').backgroundColor(PAGE_BACKGROUND)
        .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT], [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM])
        .hitTestBehavior(HitTestMode.None)
      AgentViewerScreen({ title: this.showingDraftSession ? '新建会话' : $r('app.string.agent_viewer_title'),
        sessionId: this.selected, showBack: this.showingDraftSession,
        onBack: () => { this.backToDraft() },
        sessions: this.sessions, agents: this.agents, conversations: this.conversationViews,
        commandState: this.commandState(),
        notice: this.notice.text,
        connected: this.deviceOnline(),
        preview: $attachmentPreview,
        sessionActions: () => { this.sessionMenu() },
        connectionStatus: this.deviceStatus,
        connectionDetail: this.deviceDetail,
        connectionInteractive: this.foreground && !this.creationOpen && !this.modelPickerOpen && !this.modePickerOpen,
        reconnecting: this.deviceReconnecting,
        onReconnect: () => { this.reconnect() },
        parseDocument: renderDocument,
        conversationKey: this.conversationKey,
        seed: this.composerSeed,
        onSelect: (id: string): void => { this.select(id) },
        onSend: (value: string): Promise<string> => this.submit(value),
        onRespondPermission: (permissionId: string, optionId: string): Promise<string> =>
          this.respondPermission(permissionId, optionId),
        onRespondForm: (formId: string, action: ViewerFormAction, values: ViewerFormValues): Promise<string> =>
          this.respondForm(formId, action, values),
        onRequestCommands: (): void => { this.loadSessionMetadata() },
        onOpenModel: (): void => { this.openModelPicker() },
        onOpenMode: (): void => { this.openModePicker() },
        draftCount: this.draftCount,
        onOpenDraft: (text: string): void => { this.openDraftComposer(text) },
        readAttachment: (source: string, session?: string): Promise<ViewerAttachment> => this.readAttachment(source, session) })
        // 隐藏时保留布局：Visibility.None 会让会话正文的 Web 宽度归零，恢复显示后页面缩放异常。
        .visibility(this.creationOpen || this.modelPickerOpen || this.modePickerOpen ||
          (this.draftPages.length > 0 && !this.showingDraftSession) ? Visibility.Hidden : Visibility.Visible)
      ForEach(this.draftPages, (page: DraftComposerPage) => {
        DraftComposer({ composerParams: page.params, backRequest: this.draftBackRequest,
          presented: !this.creationOpen && !this.showingDraftSession,
          onClose: (text?: string): void => { this.closeDraftPage(page, text) },
          onCreateSession: (endpointId: string, send: (id: string) => Promise<void>): boolean =>
            this.createSessionForDraft(endpointId, send),
          onSentToNewSession: (id: string): void => { this.showDraftSession(id) } })
          .visibility(this.creationOpen || this.showingDraftSession ? Visibility.Hidden : Visibility.Visible)
      }, (page: DraftComposerPage): string => page.id.toString())
      if (this.creationOpen) {
        this.creationPage()
      } else if (this.modelPickerOpen) {
        this.modelPickerPage()
      } else if (this.modePickerOpen) {
        this.modePickerPage()
      }
    }.width('100%').height('100%')
  }
}
