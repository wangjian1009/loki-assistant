import { common } from '@kit.AbilityKit'
import { AnimatorResult } from '@kit.ArkUI'
import { fileIo, fileUri } from '@kit.CoreFileKit'
import { filePreview } from '@kit.PreviewKit'
import { ComputerConnection } from 'app_ui'
import { AttachmentOpenIssue, OpenAttachment, OrgRenderer } from 'org_renderer'
import { AgentAvatar } from './AgentAvatar'
import { AgentShellStatusIcon, agentShellAppearance } from './AgentShellStatusIcon'
import { ComposerCommandRange, composerCommandAt, composerCommandReplacement } from './ComposerCommand'
import { ConversationAttachmentPreview, ViewerAttachment, ViewerAttachmentPreview,
  isPreviewImage } from './ConversationAttachmentPreview'
import { ConversationImagePreview } from './ConversationImagePreview'
import { ConversationRow, ViewerBlock, conversationRows } from './ConversationLayout'
import { FormPrompt } from './FormPrompt'
import { ViewerFormAction, ViewerFormValues } from './FormValues'
import { PermissionPrompt } from './PermissionPrompt'
import { adjacentSessionIndex } from './SessionNavigation'

export interface ViewerSession {
  id: string
  agentId: string
  title: string
  phase: string
  modelName: string
  modeName: string
}

export interface ViewerAgent {
  id: string
  name: string
  icon: string
}

export interface ViewerSessionPreview {
  sessionId: string
  blocks: ViewerBlock[]
  notice: string
  revision: number
}

export interface ViewerCommand {
  name: string
  description: string
  input_hint: string | null
}

export interface ViewerCommandState {
  commands?: ViewerCommand[]
  loading?: boolean
  error?: string
}

export interface ViewerComposerSeed {
  nonce: number
  text: string
}

const BACKGROUND: string = '#111318'
const PANEL: string = '#1B1F28'
const SELECTED: string = '#282F42'
const BORDER: string = '#303744'
const TEXT: string = '#F1F3FA'
const SECONDARY: string = '#A8B1C4'
const ACCENT: string = '#C2CCFF'
const GREEN: string = '#9AE2B9'
const RED: string = '#FFB4B1'
const AMBER: string = '#F5CF92'
const DETAIL: string = '#929DB1'
const PAGE_INSET: number = 16
const HEADER_INSET: number = 8
const COMPOSER_GAP: number = 16
const COMPOSER_HEIGHT: number = 46
const COMPOSER_RADIUS: number = 14
const HORIZONTAL_SWIPE_DISTANCE: number = 48

@Component
struct AttachmentDownloadProgress {
  @Prop label: string = '正在下载附件'
  @State private segmentOffset: number = 0
  private segmentAnimator?: AnimatorResult

  aboutToAppear(): void {
    const animation = this.getUIContext().createAnimator({
      duration: 1200, easing: 'linear', delay: 0, fill: 'none', direction: 'normal',
      iterations: -1, begin: -32, end: 120
    })
    animation.onFrame = (value: number) => { this.segmentOffset = value }
    this.segmentAnimator = animation
    animation.play()
  }

  aboutToDisappear(): void {
    this.segmentAnimator?.cancel()
    this.segmentAnimator = undefined
  }

  build() {
    Column({ space: 5 }) {
      Text(this.label).fontSize(12).fontColor(SECONDARY)
      Stack({ alignContent: Alignment.Start }) {
        Row().width(32).height(3).borderRadius(2).backgroundColor(ACCENT)
          .translate({ x: this.segmentOffset })
      }.width(120).height(3).backgroundColor(BORDER).borderRadius(2).clip(true)
        .accessibilityLevel('no-hide-descendants')
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
}

function blockLabel(kind: string): string {
  switch (kind) {
    case 'user': return '你'
    case 'assistant': return 'Agent'
    case 'thought': return '思考'
    case 'group': return '活动'
    case 'tool': return '工具'
    case 'permission': return '等待授权'
    default: return ''
  }
}

function attachmentExtension(source: string): string {
  const path = /^(?:https?|file):\/\//i.test(source) ? source.split(/[?#]/, 1)[0] : source
  // 链接中的文件名可能仍含百分号转义。
  let name = path.substring(path.lastIndexOf('/') + 1)
  try { name = decodeURIComponent(name) } catch (_) {}
  return name.match(/\.([a-zA-Z0-9]+)$/)?.[1].toLowerCase() ?? ''
}

function samePermission(current: ConversationRow, next: ConversationRow): boolean {
  const left = current.permission
  const right = next.permission
  if (!left || !right) return !left && !right
  return left.id === right.id && left.title === right.title && left.options.length === right.options.length
}

function sameForm(current: ConversationRow, next: ConversationRow): boolean {
  const left = current.form
  const right = next.form
  if (!left || !right) return !left && !right
  return JSON.stringify(left) === JSON.stringify(right)
}

@Observed
class MessageRow {
  readonly key: string
  content: ConversationRow

  constructor(conversationKey: number | string, content: ConversationRow) {
    this.key = `${conversationKey}/${content.id}`
    this.content = content
  }

  update(next: ConversationRow): void {
    const current = this.content
    if (current.kind !== next.kind || current.title !== next.title || current.text !== next.text ||
        current.depth !== next.depth || current.foldable !== next.foldable || current.collapsed !== next.collapsed ||
        !samePermission(current, next) || !sameForm(current, next)) {
      this.content = next
    }
  }
}

@Component
struct ConversationMessage {
  @ObjectLink row: MessageRow
  @Prop agentName: string = ''
  @Prop respondingPermission: string = ''
  @Prop respondingOption: string = ''
  @Prop respondedPermissions: string[] = []
  @Prop permissionErrorId: string = ''
  @Prop permissionError: string = ''
  readAttachment: (source: string) => Promise<ViewerAttachment> = () => Promise.reject(new Error('附件不可用'))
  parseDocument: (source: string, format: string) => string = () => ''
  onToggle: (row: ConversationRow) => void = () => {}
  onOpenAttachment: OpenAttachment = () => null
  onOpenWebLink: (url: string) => void = () => {}
  onContentReady: () => void = () => {}
  onRespondPermission: (permissionId: string, optionId: string) => void = () => {}
  @Prop respondingForm: string = ''
  @Prop respondedForms: string[] = []
  @Prop formErrorId: string = ''
  @Prop formError: string = ''
  onRespondForm: (formId: string, action: ViewerFormAction, values: ViewerFormValues) => void = () => {}
  @State private inlineImageDownloads: number = 0

  private label(): string {
    const content = this.row.content
    if (content.kind === 'assistant' && this.agentName) return this.agentName
    return content.title || blockLabel(content.kind)
  }

  private async readInlineImage(source: string): Promise<string> {
    this.inlineImageDownloads += 1
    try {
      const attachment = await this.readAttachment(source)
      if (!isPreviewImage(attachment.mime)) throw new Error('图片格式不受支持')
      return attachment.path
    } finally {
      this.inlineImageDownloads -= 1
    }
  }

  @Builder
  private messageBody() {
    if (this.row.content.foldable) {
      Button({ type: ButtonType.Normal }) {
        Row({ space: 8 }) {
          SymbolGlyph(this.row.content.collapsed ? $r('sys.symbol.chevron_right') : $r('sys.symbol.chevron_down'))
            .fontSize(10).fontColor([DETAIL])
          Text(this.label()).layoutWeight(1)
            .fontSize(12).fontColor(this.row.content.kind === 'permission' ? AMBER : DETAIL)
            .maxLines(this.row.content.collapsed ? 1 : 2).textOverflow({ overflow: TextOverflow.Ellipsis })
        }.width('100%')
      }.width('100%').constraintSize({ minHeight: 32 }).padding(0).backgroundColor(Color.Transparent)
        .accessibilityGroup(true)
        .accessibilityText(this.label() + (this.row.content.collapsed ? '，已折叠' : '，已展开'))
        .onClick(() => { this.onToggle(this.row.content) })
    } else if (this.label()) {
      Text(this.label()).width('100%').fontSize(13)
        .fontWeight(FontWeight.Medium).fontColor(this.row.content.kind === 'user' ? ACCENT :
          this.row.content.kind === 'assistant' ? GREEN : this.row.content.kind === 'permission' ? AMBER : SECONDARY)
    }
    if (this.row.content.text && !this.row.content.collapsed) {
      if (this.row.content.kind === 'assistant' || this.row.content.kind === 'thought' ||
        this.row.content.kind === 'tool' ||
        (this.row.content.kind === 'user' &&
          (this.row.content.text.includes('](') || this.row.content.text.includes('[[')))) {
        OrgRenderer({ source: this.row.content.text, format: 'auto',
          subdued: this.row.content.foldable, zoomEnabled: false, parse: this.parseDocument,
          readImage: (source: string): Promise<string> => this.readInlineImage(source),
          onOpenAttachment: this.onOpenAttachment,
          onOpenWebLink: this.onOpenWebLink,
          onContentReady: (): void => { this.onContentReady() } })
        if (this.inlineImageDownloads > 0) {
          AttachmentDownloadProgress({ label: '正在下载图片' })
        }
      } else {
        Text(this.row.content.text).width('100%').fontSize(15).fontColor(TEXT)
          .lineHeight(24).wordBreak(WordBreak.BREAK_ALL).copyOption(CopyOptions.LocalDevice)
      }
    }
  }

  build() {
    Row() {
      Column({ space: 6 }) {
        if (this.row.content.form) {
          FormPrompt({
            form: this.row.content.form,
            busy: this.respondingForm === this.row.content.form.id,
            submitted: this.respondedForms.includes(this.row.content.form.id),
            error: this.formErrorId === this.row.content.form.id ? this.formError : '',
            onRespond: this.onRespondForm })
        } else if (this.row.content.permission) {
          PermissionPrompt({
            permission: this.row.content.permission,
            fallbackText: this.row.content.text,
            busyOption: this.respondingPermission === this.row.content.permission.id ? this.respondingOption : '',
            submitted: this.respondedPermissions.includes(this.row.content.permission.id),
            error: this.permissionErrorId === this.row.content.permission.id ? this.permissionError : '',
            parseDocument: this.parseDocument,
            onOpenWebLink: this.onOpenWebLink,
            onRespond: this.onRespondPermission })
        } else {
          this.messageBody()
        }
      }.width('100%').alignItems(HorizontalAlign.Start)
        .padding(this.row.content.foldable ? { bottom: this.row.content.collapsed || !this.row.content.text ? 0 : 8, left: 8, right: 8 } :
          this.row.content.kind === 'user' ? { top: 10, bottom: 10, left: 12, right: 12 } : { top: 6, bottom: 6 })
        .backgroundColor(this.row.content.kind === 'user' ? SELECTED : Color.Transparent)
        .borderRadius(12)
    }.width('100%').padding({ left: this.row.content.depth * 12 })
      .border({ width: { left: this.row.content.depth > 0 ? 1 : 0 }, color: BORDER })
  }
}

interface RenderedConversation {
  sessionId: string
  rows: MessageRow[]
  notice: string
  revision: number
}

@Component
export struct AgentViewerScreen {
  @Prop title: ResourceStr
  @Prop @Watch('sessionChanged') sessionId: string = ''
  @Prop @Watch('resetConversation') conversationKey: number = 0
  @Prop @Watch('refreshPresentation') sessions: ViewerSession[] = []
  @Prop @Watch('refreshPresentation') agents: ViewerAgent[] = []
  @Prop @Watch('refreshPresentation') conversations: ViewerSessionPreview[] = []
  @Prop commandState: ViewerCommandState = {}
  @Prop notice: string = ''
  @Prop connected: boolean = false
  @Prop draftCount: number = 0
  @Prop showBack: boolean = false
  @Prop connectionStatus: string = 'checking'
  @Prop connectionDetail: string = ''
  @Prop connectionInteractive: boolean = true
  @Prop reconnecting: boolean = false
  @Link preview: ViewerAttachmentPreview | null
  @BuilderParam sessionActions?: () => void
  onSelect: (id: string) => void = () => {}
  onSend: (text: string) => Promise<string> = () => Promise.resolve('无法发送消息')
  onRespondPermission: (permissionId: string, optionId: string) => Promise<string> =
    () => Promise.resolve('无法提交回应')
  onRespondForm: (formId: string, action: ViewerFormAction, values: ViewerFormValues) => Promise<string> =
    () => Promise.resolve('无法提交表单')
  onRequestCommands: () => void = () => {}
  onOpenModel: () => void = () => {}
  onOpenMode: () => void = () => {}
  onOpenDraft: (text: string) => void = () => {}
  onBack: () => void = () => {}
  onReconnect: () => void = () => {}
  @Prop @Watch('applyComposerSeed') seed: ViewerComposerSeed = { nonce: 0, text: '' }
  readAttachment: (source: string, sessionId?: string) => Promise<ViewerAttachment> =
    () => Promise.reject(new Error('附件不可用'))
  parseDocument: (source: string, format: string) => string = () => ''
  @State private rendered: RenderedConversation[] = []
  @State private shownSessions: ViewerSession[] = []
  @State private shownAgents: ViewerAgent[] = []
  @State private previewSession: string = ''
  private readonly folds: Map<string, Map<string, boolean>> = new Map()
  @State private draft: string = ''
  @State private composerFocused: boolean = false
  @State private activeCommand: ComposerCommandRange | null = null
  @State private pendingMessages: string[] = []
  @State private sendError: string = ''
  @State private respondingPermission: string = ''
  @State private respondingOption: string = ''
  @State private respondedPermissions: string[] = []
  @State private permissionErrorId: string = ''
  @State private permissionError: string = ''
  @State private respondingForm: string = ''
  @State private respondedForms: string[] = []
  @State private formErrorId: string = ''
  @State private formError: string = ''
  private attachmentLoading: boolean = false
  @State private sessionOffset: number = 0
  @State private switchingTo: string = ''
  @State private slideDirection: number = 0
  @State private sessionWidth: number = 0
  private followTimer: number = -1
  private following: boolean = true
  private readonly histories: Map<string, Scroller> = new Map()
  private readonly composerInput: TextInputController = new TextInputController()

  aboutToAppear(): void { this.refreshPresentation() }

  aboutToDisappear(): void {
    clearTimeout(this.followTimer)
    this.followTimer = -1
    this.switchingTo = ''
  }

  private resetConversation(): void {
    this.following = true
    this.draft = ''
    this.activeCommand = null
    this.pendingMessages = []
    this.sendError = ''
    this.respondingPermission = ''
    this.respondingOption = ''
    this.respondedPermissions = []
    this.permissionErrorId = ''
    this.permissionError = ''
    this.respondingForm = ''
    this.respondedForms = []
    this.formErrorId = ''
    this.formError = ''
    this.attachmentLoading = false
    this.preview = null
  }

  private rowsFor(id: string): MessageRow[] {
    return this.rendered.find(item => item.sessionId === id)?.rows ?? []
  }

  private noticeFor(id: string): string {
    return (this.isCurrent(id) ? this.notice : '') || this.rendered.find(item => item.sessionId === id)?.notice || ''
  }

  private refreshPresentation(): void {
    if (this.slideDirection || this.switchingTo) return
    this.shownSessions = this.sessions
    this.shownAgents = this.agents
    this.refreshConversations()
  }

  private refreshConversations(foldedSession?: string): void {
    if (this.slideDirection || this.switchingTo) return
    const next = this.conversations.map((view): RenderedConversation => {
      const previous = this.rendered.find(item => item.sessionId === view.sessionId)
      if (view.sessionId !== foldedSession && previous?.revision === view.revision && previous.notice === view.notice) {
        return previous
      }
      const rows = this.updateRows(view.blocks, this.folds.get(view.sessionId) ?? new Map<string, boolean>(),
        previous?.rows ?? [], view.sessionId)
      return { sessionId: view.sessionId, rows, notice: view.notice, revision: view.revision }
    })
    const previousRevision = this.rendered.find(item => item.sessionId === this.sessionId)?.revision
    if (next.length !== this.rendered.length || next.some((item, index) => item !== this.rendered[index])) {
      this.rendered = next
    }
    if (previousRevision !== next.find(item => item.sessionId === this.sessionId)?.revision || foldedSession) {
      this.followLatest()
    }
    this.folds.forEach((_folds, id) => {
      if (!next.some(item => item.sessionId === id)) this.folds.delete(id)
    })
  }

  private updateRows(blocks: ViewerBlock[], folds: Map<string, boolean>, previous: MessageRow[],
    key: number | string): MessageRow[] {
    const existing = new Map<string, MessageRow>()
    previous.forEach(row => existing.set(row.content.id, row))
    const rows = conversationRows(blocks, folds).map((content: ConversationRow): MessageRow => {
      const row = existing.get(content.id)
      if (!row) return new MessageRow(key, content)
      row.update(content)
      return row
    })
    return rows.length !== previous.length || rows.some((row, index) => row !== previous[index]) ? rows : previous
  }

  private history(id: string): Scroller {
    const existing = this.histories.get(id)
    if (existing) return existing
    const scroller = new Scroller()
    this.histories.set(id, scroller)
    return scroller
  }

  private followLatest(): void {
    if (!this.following || this.followTimer !== -1 || this.rowsFor(this.sessionId).length === 0) return
    this.followTimer = setTimeout(() => {
      this.followTimer = -1
      if (this.following && this.rowsFor(this.sessionId).length > 0) {
        this.history(this.sessionId).scrollToIndex(this.rowsFor(this.sessionId).length - 1, false, ScrollAlign.END)
      }
    }, 16)
  }

  private async send(): Promise<void> {
    const text = this.draft
    if (!this.sessionId || !text.trim() || text.trim() === '/' || this.pendingMessages.includes(text)) return
    const key = this.conversationKey
    this.pendingMessages = [...this.pendingMessages, text]
    this.sendError = ''
    try {
      const error = await this.onSend(text)
      if (this.conversationKey !== key) return
      if (error) {
        this.sendError = error
      } else {
        if (this.draft === text) {
          this.draft = ''
          this.activeCommand = null
        }
        this.following = true
        this.followLatest()
      }
    } catch (_) {
      if (this.conversationKey === key) this.sendError = '无法发送消息'
    } finally {
      if (this.conversationKey === key) {
        this.pendingMessages = this.pendingMessages.filter(message => message !== text)
      }
    }
  }

  private async respondPermission(permissionId: string, optionId: string): Promise<void> {
    if (!this.sessionId || this.respondingPermission) return
    const key = this.conversationKey
    this.respondingPermission = permissionId
    this.respondingOption = optionId
    this.permissionError = ''
    try {
      const error = await this.onRespondPermission(permissionId, optionId)
      if (this.conversationKey !== key) return
      if (error) {
        this.permissionErrorId = permissionId
        this.permissionError = error
      } else if (!this.respondedPermissions.includes(permissionId)) {
        // 提交成功后保持选项禁用，等待服务端推送刷新，只有失败才恢复可点击重试。
        this.respondedPermissions.push(permissionId)
      }
    } catch (_) {
      if (this.conversationKey === key) {
        this.permissionErrorId = permissionId
        this.permissionError = '无法提交回应'
      }
    } finally {
      if (this.conversationKey === key) {
        this.respondingPermission = ''
        this.respondingOption = ''
      }
    }
  }

  private async respondForm(formId: string, action: ViewerFormAction, values: ViewerFormValues): Promise<void> {
    if (!this.sessionId || this.respondingForm || this.respondedForms.includes(formId)) return
    const key = this.conversationKey
    this.respondingForm = formId
    this.formErrorId = ''
    this.formError = ''
    try {
      const error = await this.onRespondForm(formId, action, values)
      if (this.conversationKey !== key) return
      if (error) {
        this.formErrorId = formId
        this.formError = error
      } else {
        this.respondedForms.push(formId)
      }
    } catch (_) {
      if (this.conversationKey === key) {
        this.formErrorId = formId
        this.formError = '无法提交表单'
      }
    } finally {
      if (this.conversationKey === key) this.respondingForm = ''
    }
  }

  private async openWebLink(url: string): Promise<void> {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext
      await context.openLink(url, { appLinkingOnly: false })
    } catch (_) {
      try {
        this.getUIContext().getPromptAction().showToast({ message: '无法打开网页链接' })
      } catch (_) {
        console.warn('无法显示打开网页链接的错误提示')
      }
    }
  }

  private openAttachment(source: string, session: string,
    onDownload: () => void): Promise<AttachmentOpenIssue | undefined> | null {
    if (!this.isCurrent(session) || this.attachmentLoading || this.preview || this.switchingTo) return null
    this.attachmentLoading = true
    return this.previewAttachment(source, session, this.conversationKey, onDownload)
  }

  private async canPreviewExtension(extension: string): Promise<boolean> {
    if (!extension || !canIUse('SystemCapability.FileManagement.FilePreview.Core')) return false
    const context = this.getUIContext().getHostContext()
    if (!context) throw new Error('无法取得应用上下文')
    let directory: string | undefined
    let temporaryFile: string | undefined
    try {
      directory = await fileIo.mkdtemp(context.cacheDir + '/loki-preview-XXXXXX')
      const path = `${directory}/attachment.${extension}`
      // 系统只检查实际存在的文件，因此用同后缀的空文件查询。
      const file = await fileIo.open(path, fileIo.OpenMode.CREATE | fileIo.OpenMode.WRITE_ONLY)
      temporaryFile = path
      await fileIo.close(file)
      return await filePreview.canPreview(context, fileUri.getUriFromPath(path))
    } catch (_) {
      throw new Error('无法检查附件预览格式')
    } finally {
      if (directory) {
        try {
          if (temporaryFile) await fileIo.unlink(temporaryFile)
          await fileIo.rmdir(directory)
        } catch (_) {
          console.warn('无法清理附件预览目录')
        }
      }
    }
  }

  private async previewAttachment(source: string, session: string, key: number,
    onDownload: () => void): Promise<AttachmentOpenIssue | undefined> {
    try {
      const extension = attachmentExtension(source)
      const builtIn = ['org', 'png', 'jpg', 'jpeg', 'gif', 'webp'].includes(extension)
      if (!builtIn && !await this.canPreviewExtension(extension)) return 'unsupported'
      if (key !== this.conversationKey || !this.isCurrent(session)) return
      onDownload()
      const attachment = await this.readAttachment(source, session)
      if (key !== this.conversationKey || !this.isCurrent(session)) return
      const isOrg = extension === 'org' || attachment.mime === 'text/org' || attachment.name.toLowerCase().endsWith('.org')
      if (!isOrg && !isPreviewImage(attachment.mime)) {
        try {
          const context = this.getUIContext().getHostContext()
          const uri = fileUri.getUriFromPath(attachment.path)
          if (context && await filePreview.canPreview(context, uri)) {
            if (key !== this.conversationKey || !this.isCurrent(session)) return
            await filePreview.openPreview(context, { uri, title: attachment.name, mimeType: attachment.mime })
            return
          }
        } catch (_) {
          // 系统预览不可用时，仍可另存已下载的附件。
        }
      }
      const orgSource = isOrg ? await fileIo.readText(attachment.path) : undefined
      if (key === this.conversationKey && this.isCurrent(session)) {
        this.preview = { attachment, orgSource }
      }
    } catch (_) {
      if (key === this.conversationKey && this.isCurrent(session)) return 'failed'
    } finally {
      if (key === this.conversationKey && this.isCurrent(session)) this.attachmentLoading = false
    }
    return undefined
  }

  private toggleFold(row: ConversationRow): void {
    const folds = this.folds.get(this.sessionId) ?? new Map<string, boolean>()
    folds.set(row.id, !row.collapsed)
    this.folds.set(this.sessionId, folds)
    if (!row.collapsed) this.following = true
    this.refreshConversations(this.sessionId)
  }

  private selected(id: string): ViewerSession | undefined {
    return this.shownSessions.find(session => session.id === id)
  }

  private adjacentSession(direction: number): ViewerSession | undefined {
    const current = this.shownSessions.findIndex(session => session.id === this.sessionId)
    return this.shownSessions[adjacentSessionIndex(current, this.shownSessions.length, direction)]
  }

  private pageIds(): string[] {
    const adjacent = [this.adjacentSession(-1)?.id ?? '', this.adjacentSession(1)?.id ?? '', this.previewSession]
    return [this.sessionId, ...adjacent.filter((id, index) => id && id !== this.sessionId && adjacent.indexOf(id) === index)]
  }

  private isCurrent(id: string): boolean {
    return id === this.sessionId
  }

  private clearPreview(): void {
    this.slideDirection = 0
    this.previewSession = ''
    this.refreshPresentation()
  }

  private pageOffset(id: string): number {
    if (this.isCurrent(id)) return this.sessionOffset
    const direction = id === this.previewSession ? this.slideDirection : this.adjacentSession(1)?.id === id ? 1 : -1
    return this.sessionOffset + direction * this.sessionWidth
  }

  private resetSessionOffset(): void {
    if (this.switchingTo) return
    if (this.sessionOffset === 0) {
      this.clearPreview()
      return
    }
    this.getUIContext().animateTo({
      duration: 160,
      curve: Curve.EaseOut,
      onFinish: () => {
        if (this.sessionOffset === 0 && !this.switchingTo) this.clearPreview()
      }
    }, () => {
      this.sessionOffset = 0
    })
  }

  private dragSession(event: GestureEvent): void {
    if (this.preview || this.switchingTo || this.shownSessions.length < 2 || this.sessionWidth <= 0) return
    const direction = event.offsetX < 0 ? 1 : -1
    if (this.slideDirection !== direction) {
      const adjacent = this.adjacentSession(direction)
      if (!adjacent) return
      this.slideDirection = direction
      this.previewSession = adjacent.id
    }
    this.sessionOffset = Math.min(this.sessionWidth, Math.max(-this.sessionWidth, event.offsetX))
  }

  private swipeSession(event: GestureEvent): void {
    if (Math.abs(event.offsetX) >= HORIZONTAL_SWIPE_DISTANCE && Math.abs(event.offsetX) >= Math.abs(event.offsetY)) {
      this.switchSession(event.offsetX < 0 ? 1 : -1)
    } else {
      this.resetSessionOffset()
    }
  }

  private switchSession(direction: number): void {
    if (this.preview || this.switchingTo) return
    const next = this.slideDirection === direction ? this.selected(this.previewSession) : this.adjacentSession(direction)
    if (!next) {
      this.resetSessionOffset()
      return
    }
    if (this.sessionWidth <= 0) {
      this.onSelect(next.id)
      return
    }
    const target = next.id
    const outgoing = -direction * this.sessionWidth
    this.switchingTo = target
    this.slideDirection = direction
    this.previewSession = target
    this.getUIContext().animateTo({
      duration: 205, curve: Curve.EaseOut, onFinish: () => {
        if (this.switchingTo !== target) return
        if (this.preview || !this.sessions.some(session => session.id === target)) {
          this.switchingTo = ''
          this.resetSessionOffset()
          return
        }
        this.onSelect(target)
      }
    }, () => { this.sessionOffset = outgoing })
  }

  private sessionChanged(): void {
    this.switchingTo = ''
    this.sessionOffset = 0
    this.clearPreview()
    const pages = this.pageIds()
    this.histories.forEach((_scroller, id) => {
      if (!pages.includes(id)) this.histories.delete(id)
    })
  }

  @Builder
  private chatHeader(id: string) {
    Column({ space: 2 }) {
      Row({ space: 4 }) {
        ComputerConnection({ status: this.connectionStatus, reconnecting: this.reconnecting, detail: this.connectionDetail,
          compact: true, interactive: this.connectionInteractive && this.isCurrent(id) && !this.preview,
          onReconnect: this.onReconnect })
        if (this.showBack && this.isCurrent(id)) {
          Button({ type: ButtonType.Normal }) {
            SymbolGlyph($r('sys.symbol.chevron_left')).fontSize(18).fontColor([ACCENT])
          }.width(44).height(44).padding(0).backgroundColor(Color.Transparent).accessibilityText('返回草稿')
            .onClick(() => { this.onBack() })
        }
        if (this.selected(id)?.agentId) {
          AgentAvatar({ name: this.agent(id)?.name ?? this.selected(id)?.agentId ?? '',
            source: this.agent(id)?.icon ?? '', avatarSize: 20 })
        }
        Text(this.selected(id)?.title || this.title)
          .fontSize(18).fontWeight(FontWeight.Medium).fontColor(TEXT).layoutWeight(1)
          .maxLines(1).wordBreak(WordBreak.BREAK_ALL).textOverflow({ overflow: TextOverflow.Ellipsis })
        if (this.sessionActions) {
          if (this.isCurrent(id)) {
            this.sessionActions()
          } else {
            Row({ space: 3 }) {
              Circle().width(3).height(3).fill(ACCENT)
              Circle().width(3).height(3).fill(ACCENT)
              Circle().width(3).height(3).fill(ACCENT)
            }.width(44).height(44).justifyContent(FlexAlign.Center)
          }
        }
      }.width('100%').padding({ left: HEADER_INSET, right: HEADER_INSET })
      Row({ space: 10 }) {
        Row({ space: 12 }) {
          if (this.selected(id)) {
            Row({ space: 5 }) {
              AgentShellStatusIcon({ phase: this.headerPhase(id), iconSize: 12 })
                .accessibilityLevel('no-hide-descendants')
              Text(agentShellAppearance(this.headerPhase(id)).label)
                .fontSize(12).fontColor(agentShellAppearance(this.headerPhase(id)).color)
            }.flexShrink(0)
          }
        }.layoutWeight(1)
        if (this.selected(id)) {
          this.modelButton(id)
          this.modeButton(id)
        }
      }.width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET })
    }.width('100%').padding({ top: 5, bottom: 6 })
  }

  @Builder
  private modelButton(id: string) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 4 }) {
        Text(this.selected(id)?.modelName || '模型').fontSize(12).fontColor(ACCENT)
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).flexShrink(1)
        SymbolGlyph($r('sys.symbol.chevron_down')).fontSize(11).fontColor([ACCENT]).flexShrink(0)
      }.constraintSize({ maxWidth: 86 })
    }.height(20).constraintSize({ minWidth: 44 }).padding({ top: 0, bottom: 0, left: 8, right: 8 }).flexShrink(0)
      .backgroundColor(PANEL).borderRadius(6)
      .accessibilityText(this.selected(id)?.modelName ? `模型，${this.selected(id)?.modelName}` : '模型')
      .enabled(this.isCurrent(id) && this.connected).onClick(() => { this.onOpenModel() })
  }

  @Builder
  private modeButton(id: string) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 4 }) {
        Text(this.selected(id)?.modeName || '模式').fontSize(12).fontColor(ACCENT)
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).flexShrink(1)
        SymbolGlyph($r('sys.symbol.chevron_down')).fontSize(11).fontColor([ACCENT]).flexShrink(0)
      }.constraintSize({ maxWidth: 86 })
    }.height(20).constraintSize({ minWidth: 44 }).padding({ top: 0, bottom: 0, left: 8, right: 8 }).flexShrink(0)
      .backgroundColor(PANEL).borderRadius(6)
      .accessibilityText(this.selected(id)?.modeName ? `模式，${this.selected(id)?.modeName}` : '模式')
      .enabled(this.isCurrent(id) && this.connected).onClick(() => { this.onOpenMode() })
  }

  private headerPhase(id: string): string {
    return this.connected ? this.selected(id)?.phase ?? 'unknown' : 'disconnected'
  }

  private agent(sessionId: string): ViewerAgent | undefined {
    const id = this.selected(sessionId)?.agentId
    return this.shownAgents.find(agent => agent.id === id)
  }

  @Builder
  private chat(id: string) {
    Stack() {
      List({ scroller: this.history(id), space: 8 }) {
        ForEach(this.rowsFor(id), (row: MessageRow) => {
          ListItem() {
            ConversationMessage({ row: row, agentName: this.agent(id)?.name ?? '',
              readAttachment: (source: string): Promise<ViewerAttachment> => this.readAttachment(source, id),
              parseDocument: this.parseDocument,
              respondingPermission: this.respondingPermission,
              respondingOption: this.respondingOption,
              respondedPermissions: this.respondedPermissions,
              permissionErrorId: this.permissionErrorId,
              permissionError: this.permissionError,
              respondingForm: this.respondingForm,
              respondedForms: this.respondedForms,
              formErrorId: this.formErrorId,
              formError: this.formError,
              onToggle: (item: ConversationRow): void => { if (this.isCurrent(id)) this.toggleFold(item) },
              onOpenAttachment: (source: string, onDownload: () => void): Promise<AttachmentOpenIssue | undefined> | null =>
                this.openAttachment(source, id, onDownload),
              onOpenWebLink: (url: string): void => { if (this.isCurrent(id)) void this.openWebLink(url) },
              onContentReady: (): void => { if (this.isCurrent(id)) this.followLatest() },
              onRespondPermission: (permissionId: string, optionId: string): void => {
                if (this.isCurrent(id)) this.respondPermission(permissionId, optionId)
              },
              onRespondForm: (formId: string, action: ViewerFormAction, values: ViewerFormValues): void => {
                if (this.isCurrent(id)) this.respondForm(formId, action, values)
              } })
          }
        }, (row: MessageRow) => row.key)
      }.width('100%').height('100%')
        .contentStartOffset(12).contentEndOffset(COMPOSER_GAP).stackFromEnd(true)
        .edgeEffect(EdgeEffect.None).scrollBar(this.isCurrent(id) ? BarState.Auto : BarState.Off)
        .onAreaChange(() => { if (this.isCurrent(id)) this.followLatest() })
        .onWillScroll((offset: number, _state: ScrollState, source: ScrollSource) => {
          if (this.isCurrent(id) && offset !== 0 && (source === ScrollSource.DRAG ||
            source === ScrollSource.OTHER_USER_INPUT || source === ScrollSource.SCROLL_BAR)) this.following = false
        })
        .onScrollStop(() => {
          if (this.isCurrent(id) && this.history(id).isAtEnd()) this.following = true
        })
    }.width('100%').layoutWeight(1)
  }

  @Builder
  private sessionPage(id: string) {
    Column() {
      this.chatHeader(id)
      Column() {
        Divider().color(BORDER).strokeWidth(0.5)
        this.chat(id)
        if (this.noticeFor(id)) {
          Text(this.noticeFor(id)).width('100%').fontSize(13).fontColor(SECONDARY)
            .padding({ top: 4, bottom: 4 })
        }
      }.width('100%').layoutWeight(1).padding({ left: PAGE_INSET, right: PAGE_INSET })
    }.width('100%').height('100%').backgroundColor(BACKGROUND)
      .visibility(this.isCurrent(id) || this.sessionWidth > 0 ? Visibility.Visible : Visibility.Hidden)
      .hitTestBehavior(this.isCurrent(id) ? HitTestMode.Default : HitTestMode.None)
      .accessibilityLevel(this.isCurrent(id) ? 'auto' : 'no-hide-descendants')
      .translate({ x: this.pageOffset(id) })
  }

  private updateActiveCommand(start: number, end: number): void {
    const previous = this.activeCommand
    const command = this.composerFocused ? composerCommandAt(this.draft, start, end) : null
    this.activeCommand = command
    if (command && (!previous || previous.start !== command.start)) this.onRequestCommands()
  }

  private matchingCommands(): ViewerCommand[] {
    const prefix = this.activeCommand?.query ?? ''
    return (this.commandState.commands ?? []).filter(command =>
      command.name.toLowerCase().startsWith(prefix))
  }

  private updateDraft(text: string): void {
    this.draft = text
    const selection = this.composerInput.getSelection()
    this.updateActiveCommand(selection.start ?? 0, selection.end ?? 0)
  }

  private insertCommand(command: ViewerCommand): void {
    const range = this.activeCommand
    if (!range) return
    const replacement = composerCommandReplacement(this.draft, range, command.name)
    this.activeCommand = null
    this.composerInput.deleteText({ start: replacement.start, end: replacement.end })
    this.composerInput.addText(replacement.text, { offset: replacement.start })
    this.composerInput.caretPosition(replacement.start + replacement.text.length)
  }

  @Builder
  private commandSuggestions(commands: ViewerCommand[]) {
    Column() {
      if (this.commandState.loading) {
        Text('正在读取命令…').fontSize(13).fontColor(SECONDARY).padding(12)
      } else if (this.commandState.error) {
        Row({ space: 8 }) {
          Text(this.commandState.error).fontSize(13).fontColor(SECONDARY).layoutWeight(1)
          Button('重试', { type: ButtonType.Normal }).height(44).focusOnTouch(false)
            .fontSize(13).fontColor(ACCENT).backgroundColor(Color.Transparent)
            .onClick(() => { this.onRequestCommands() })
        }.width('100%').padding({ left: 12, right: 4 })
      } else if (commands.length > 0) {
        Scroll() {
          Column() {
            ForEach(commands, (command: ViewerCommand) => {
              Button({ type: ButtonType.Normal }) {
                Column({ space: 2 }) {
                  Text(`/${command.name}`).fontSize(15).fontWeight(FontWeight.Medium).fontColor(ACCENT)
                  if (command.description || command.input_hint) {
                    Text([command.description, command.input_hint ?? ''].filter(text => text.length > 0).join(' · '))
                      .fontSize(12).fontColor(SECONDARY).maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
                  }
                }.width('100%').alignItems(HorizontalAlign.Start)
              }.width('100%').constraintSize({ minHeight: 52 }).padding({ top: 6, bottom: 6, left: 12, right: 12 })
                .backgroundColor(Color.Transparent).focusOnTouch(false)
                .onClick(() => { this.insertCommand(command) })
            }, (command: ViewerCommand) => command.name)
          }.width('100%')
        }.width('100%').constraintSize({ maxHeight: 156 }).scrollBar(BarState.Auto)
      } else if (this.commandState.commands) {
        Text(this.commandState.commands.length ? '没有匹配的命令' : '当前会话没有可用命令')
          .fontSize(13).fontColor(SECONDARY).padding(12)
      }
    }.width('100%').alignItems(HorizontalAlign.Start).margin({ bottom: 4 }).borderRadius(14)
      .backgroundColor(PANEL).border({ width: 1, color: BORDER }).clip(true)
  }

  private applyComposerSeed(): void {
    this.draft = this.seed.text
  }

  @Builder
  private draftButton() {
    Button({ type: ButtonType.Normal }) {
      Stack({ alignContent: Alignment.TopEnd }) {
        Row() {
          SymbolGlyph($r('sys.symbol.pencil_line')).fontSize(18).fontColor([ACCENT])
        }.width('100%').height('100%').justifyContent(FlexAlign.Center)
        if (this.draftCount > 0) {
          Text(this.draftCount > 99 ? '99+' : this.draftCount.toString())
            .fontSize(10).fontWeight(FontWeight.Medium).fontColor('#182143')
            .height(16).constraintSize({ minWidth: 16 }).padding({ left: 3, right: 3 })
            .textAlign(TextAlign.Center).backgroundColor(ACCENT).borderRadius(8)
            .margin({ top: 2, right: 2 }).accessibilityLevel('no')
        }
      }.width('100%').height('100%')
    }.width(COMPOSER_HEIGHT).height(COMPOSER_HEIGHT).padding(0).borderRadius(COMPOSER_RADIUS).flexShrink(0)
      .backgroundColor(PANEL)
      .accessibilityText(this.draftCount > 0 ? `草稿，${this.draftCount} 份草稿` : '草稿')
      .onClick(() => { this.onOpenDraft(this.draft) })
  }

  @Builder
  private composer() {
    Column({ space: 4 }) {
      if (this.sendError) {
        Text(this.sendError).width('100%').fontSize(12).fontColor(RED)
      }
      if (this.sessionId && this.activeCommand &&
        (this.commandState.loading || this.commandState.error || this.commandState.commands)) {
        this.commandSuggestions(this.matchingCommands())
      }
      Row({ space: 8 }) {
        this.draftButton()
        TextInput({ placeholder: '输入消息', text: this.draft, controller: this.composerInput }).layoutWeight(1)
          .fontSize(15).fontColor(TEXT).placeholderColor(SECONDARY).backgroundColor(PANEL)
          .height(COMPOSER_HEIGHT).borderRadius(COMPOSER_RADIUS)
          .enterKeyType(EnterKeyType.Send).enabled(!!this.sessionId)
          .onFocus(() => {
            this.composerFocused = true
            this.following = true
            this.followLatest()
            const selection = this.composerInput.getSelection()
            this.updateActiveCommand(selection.start ?? 0, selection.end ?? 0)
          })
          .onBlur(() => { this.composerFocused = false; this.activeCommand = null })
          .onTextSelectionChange((start: number, end: number) => { this.updateActiveCommand(start, end) })
          .onChange((text: string) => { this.updateDraft(text) })
          .onSubmit((_key: EnterKeyType, event: SubmitEvent) => {
            event.keepEditableState()
            this.draft = event.text
            this.send()
          })
        Button(this.pendingMessages.includes(this.draft) ? '发送中' : '发送',
          { type: ButtonType.Normal }).height(COMPOSER_HEIGHT)
          .fontSize(14).fontColor('#182143').backgroundColor(ACCENT)
          .borderRadius(COMPOSER_RADIUS).padding({ left: 18, right: 18 })
          .enabled(!!this.sessionId && !!this.draft.trim() && this.draft.trim() !== '/' &&
            !this.pendingMessages.includes(this.draft))
          .onClick(() => { this.send() })
      }.width('100%')
    }.width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET, top: 4, bottom: 8 })
  }

  build() {
    Stack({ alignContent: Alignment.TopStart }) {
      Column() {
        Stack({ alignContent: Alignment.TopStart }) {
          ForEach(this.pageIds(), (id: string) => {
            this.sessionPage(id)
          }, (id: string) => 'session/' + id)
        }.width('100%').layoutWeight(1)
          .clip(true)
          .onSizeChange((_old: SizeOptions, current: SizeOptions) => {
            this.sessionWidth = Number(current.width)
          })
          // 允许会话横滑与富文本 Web 组件的手势并行识别。
          .parallelGesture(PanGesture({ direction: PanDirection.Horizontal })
            .onActionUpdate((event: GestureEvent) => { this.dragSession(event) })
            .onActionEnd((event: GestureEvent) => { this.swipeSession(event) })
            .onActionCancel(() => { this.resetSessionOffset() }))
        this.composer()
      }.width('100%').height('100%')
        .accessibilityLevel(this.preview ? 'no-hide-descendants' : 'auto')

      if (this.preview) {
        if (this.preview.orgSource === undefined && isPreviewImage(this.preview.attachment.mime)) {
          ConversationImagePreview({ attachment: this.preview.attachment, onClose: () => { this.preview = null } })
        } else {
          ConversationAttachmentPreview({ attachment: this.preview.attachment, orgSource: this.preview.orgSource,
            parseDocument: this.parseDocument, onOpenWebLink: (url: string): void => { void this.openWebLink(url) },
            onClose: () => { this.preview = null } })
        }
      }
    }.width('100%').height('100%').backgroundColor(BACKGROUND)
  }
}
