import { AnimatorResult } from '@kit.ArkUI'
import { fileIo } from '@kit.CoreFileKit'
import { OrgRenderer } from 'org_renderer'
import { AgentAvatar } from './AgentAvatar'
import { AgentShellStatusIcon, agentShellAppearance } from './AgentShellStatusIcon'
import { ComposerCommandRange, composerCommandAt, composerCommandReplacement } from './ComposerCommand'
import { ConversationAttachmentPreview, ViewerAttachment, ViewerAttachmentPreview,
  isPreviewImage } from './ConversationAttachmentPreview'
import { ConversationImagePreview } from './ConversationImagePreview'
import { ConversationRow, ViewerBlock, conversationRows } from './ConversationLayout'
import { adjacentSessionIndex } from './SessionNavigation'

export interface ViewerSession {
  id: string
  agentId: string
  title: string
  phase: string
}

export interface ViewerAgent {
  id: string
  name: string
  icon: string
}

export interface ViewerSessionPreview {
  sessionId: string
  blocks: ViewerBlock[]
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
const COMPOSER_GAP: number = 16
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

@Observed
class MessageRow {
  readonly key: string
  readonly previewSessionId?: string
  content: ConversationRow

  constructor(conversationKey: number | string, content: ConversationRow, previewSessionId?: string) {
    this.key = `${conversationKey}/${content.id}`
    this.previewSessionId = previewSessionId
    this.content = content
  }

  update(next: ConversationRow): boolean {
    const current = this.content
    if (current.kind !== next.kind || current.title !== next.title || current.text !== next.text ||
        current.depth !== next.depth || current.foldable !== next.foldable || current.collapsed !== next.collapsed) {
      this.content = next
      return true
    }
    return false
  }
}

@Component
struct ConversationMessage {
  @ObjectLink row: MessageRow
  @Prop agentName: string = ''
  @Prop attachmentStatus: boolean | undefined = undefined
  readAttachment: (source: string) => Promise<ViewerAttachment> = () => Promise.reject(new Error('附件不可用'))
  parseDocument: (source: string, format: string) => string = () => ''
  onToggle: (row: ConversationRow) => void = () => {}
  onOpenAttachment: (rowId: string, source: string) => void = () => {}
  onContentReady: () => void = () => {}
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

  build() {
    Row() {
      Column({ space: 6 }) {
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
              (this.row.content.text.includes('![图片](') || this.row.content.text.includes('](file:')))) {
            OrgRenderer({ source: this.row.content.text, format: this.row.content.kind === 'user' ? 'markdown' : 'auto',
              subdued: this.row.content.foldable, parse: this.parseDocument,
              readImage: (source: string): Promise<string> => this.readInlineImage(source),
              onOpenAttachment: (source: string): void => { this.onOpenAttachment(this.row.content.id, source) },
              onContentReady: (): void => { this.onContentReady() } })
            if (this.attachmentStatus === true) {
              AttachmentDownloadProgress()
            } else if (this.inlineImageDownloads > 0) {
              AttachmentDownloadProgress({ label: '正在下载图片' })
            } else if (this.attachmentStatus === false) {
              Text('附件下载或读取失败，重新点击可重试').fontSize(12).fontColor(RED)
            }
          } else {
            Text(this.row.content.text).width('100%').fontSize(15).fontColor(TEXT)
              .lineHeight(24).wordBreak(WordBreak.BREAK_ALL).copyOption(CopyOptions.LocalDevice)
          }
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

@Component
export struct AgentViewerScreen {
  @Prop title: ResourceStr
  @Prop @Watch('sessionChanged') sessionId: string = ''
  @Prop @Watch('resetConversation') conversationKey: number = 0
  @Prop sessions: ViewerSession[] = []
  @Prop agents: ViewerAgent[] = []
  @Prop adjacentViews: ViewerSessionPreview[] = []
  @Prop @Watch('refreshRows') blocks: ViewerBlock[] = []
  @Prop commandState: ViewerCommandState = {}
  @Prop modelName: string = ''
  @Prop notice: string = ''
  @Prop canRetry: boolean = false
  @Prop connected: boolean = false
  @Prop connectionColor: string = SECONDARY
  @Prop connectionLabel: string = '离线'
  @Prop reconnecting: boolean = false
  @Link preview: ViewerAttachmentPreview | null
  @BuilderParam sessionActions?: () => void
  onSelect: (id: string) => void = () => {}
  onRetry: () => void = () => {}
  onSend: (text: string) => Promise<string> = () => Promise.resolve('无法发送消息')
  onRequestCommands: () => void = () => {}
  onOpenModel: () => void = () => {}
  readAttachment: (source: string, sessionId?: string) => Promise<ViewerAttachment> =
    () => Promise.reject(new Error('附件不可用'))
  parseDocument: (source: string, format: string) => string = () => ''
  @State private rows: MessageRow[] = []
  private readonly folds: Map<string, boolean> = new Map()
  @State private draft: string = ''
  @State private composerFocused: boolean = false
  @State private activeCommand: ComposerCommandRange | null = null
  @State private pendingMessages: string[] = []
  @State private sendError: string = ''
  @State private attachmentDownloads: Map<string, boolean> = new Map()
  @State private sessionOffset: number = 0
  @State private switchingTo: string = ''
  @State private slideDirection: number = 0
  private sessionWidth: number = 0
  private followTimer: number = -1
  private following: boolean = true
  private readonly history: Scroller = new Scroller()
  private readonly composerInput: TextInputController = new TextInputController()

  aboutToAppear(): void { this.refreshRows() }

  aboutToDisappear(): void {
    clearTimeout(this.followTimer)
    this.followTimer = -1
    this.switchingTo = ''
  }

  private resetConversation(): void {
    this.folds.clear()
    this.rows = []
    this.following = true
    this.draft = ''
    this.activeCommand = null
    this.pendingMessages = []
    this.sendError = ''
    this.attachmentDownloads = new Map()
    this.preview = null
    this.refreshRows()
  }

  private refreshRows(): void {
    const existing = new Map<string, MessageRow>()
    this.rows.forEach(row => existing.set(row.content.id, row))
    let contentChanged = false
    const rows = conversationRows(this.blocks, this.folds).map((content: ConversationRow): MessageRow => {
      const row = existing.get(content.id)
      if (!row) return new MessageRow(this.conversationKey, content)
      if (row.update(content)) contentChanged = true
      return row
    })
    if (rows.length !== this.rows.length || rows.some((row, index) => row !== this.rows[index])) {
      this.rows = rows
      contentChanged = true
    }
    if (contentChanged) this.followLatest()
  }

  private followLatest(): void {
    if (!this.following || this.followTimer !== -1 || this.rows.length === 0) return
    this.followTimer = setTimeout(() => {
      this.followTimer = -1
      if (this.following && this.rows.length > 0) {
        this.history.scrollToIndex(this.rows.length - 1, false, ScrollAlign.END)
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

  private async openAttachment(rowId: string, source: string): Promise<void> {
    if (this.attachmentDownloads.get(rowId) === true) return
    const key = this.conversationKey
    this.attachmentDownloads.set(rowId, true)
    this.followLatest()
    try {
      const attachment = await this.readAttachment(source)
      const orgSource = attachment.name.toLowerCase().endsWith('.org') ?
        await fileIo.readText(attachment.path) : undefined
      if (key !== this.conversationKey) return
      this.attachmentDownloads.delete(rowId)
      if (!this.preview && !this.switchingTo) this.preview = { attachment, orgSource }
    } catch (_) {
      if (key === this.conversationKey) this.attachmentDownloads.set(rowId, false)
    } finally {
      if (key === this.conversationKey) this.followLatest()
    }
  }

  private toggleFold(row: ConversationRow): void {
    this.folds.set(row.id, !row.collapsed)
    if (!row.collapsed) this.following = true
    this.refreshRows()
  }

  private selected(id: string): ViewerSession | undefined {
    return this.sessions.find(session => session.id === id)
  }

  private adjacentSession(direction: number): ViewerSession | undefined {
    const current = this.sessions.findIndex(session => session.id === this.sessionId)
    return this.sessions[adjacentSessionIndex(current, this.sessions.length, direction)]
  }

  private headerSession(interactive: boolean): string {
    if (interactive) return this.sessionId
    return this.switchingTo || (this.adjacentSession(this.slideDirection)?.id ?? '')
  }

  private resetSessionOffset(): void {
    if (this.sessionOffset === 0 || this.switchingTo) return
    this.getUIContext().animateTo({
      duration: 160,
      curve: Curve.EaseOut,
      onFinish: () => {
        if (this.sessionOffset === 0 && !this.switchingTo) this.slideDirection = 0
      }
    }, () => {
      this.sessionOffset = 0
    })
  }

  private dragSession(event: GestureEvent): void {
    if (this.preview || this.switchingTo || this.sessions.length < 2 || this.sessionWidth <= 0) return
    const direction = event.offsetX < 0 ? 1 : -1
    if (!this.adjacentSession(direction)) return
    this.slideDirection = direction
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
    const next = this.adjacentSession(direction)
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
    this.getUIContext().animateTo({
      duration: 205, curve: Curve.EaseOut, onFinish: () => {
        if (this.switchingTo !== target) return
        if (this.preview || !this.sessions.some(session => session.id === target)) {
          this.switchingTo = ''
          this.resetSessionOffset()
          return
        }
        this.onSelect(target)
        this.sessionChanged()
      }
    }, () => { this.sessionOffset = outgoing })
  }

  private sessionChanged(): void {
    this.switchingTo = ''
    this.slideDirection = 0
    this.sessionOffset = 0
  }

  @Builder
  private chatHeader(interactive: boolean) {
    Column({ space: 2 }) {
      Row({ space: 10 }) {
        Row({ space: 6 }) {
          if (this.selected(this.headerSession(interactive))?.agentId) {
            AgentAvatar({ name: this.agent(this.headerSession(interactive))?.name ??
              this.selected(this.headerSession(interactive))?.agentId ?? '',
              source: this.agent(this.headerSession(interactive))?.icon ?? '', avatarSize: 20 })
          }
          Text(this.selected(this.headerSession(interactive))?.title || this.title)
            .fontSize(18).fontWeight(FontWeight.Medium)
            .fontColor(TEXT).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).flexShrink(1)
        }.layoutWeight(1)
        if (this.sessionActions) {
          if (interactive) {
            this.sessionActions()
          } else {
            Row({ space: 3 }) {
              Circle().width(3).height(3).fill(ACCENT)
              Circle().width(3).height(3).fill(ACCENT)
              Circle().width(3).height(3).fill(ACCENT)
            }.width(44).height(44).justifyContent(FlexAlign.Center)
          }
        }
      }.width('100%')
      Row({ space: 10 }) {
        Row({ space: 12 }) {
          Row({ space: 5 }) {
            if (this.reconnecting) {
              LoadingProgress().width(12).height(12).color(this.connectionColor).flexShrink(0)
            } else {
              Circle().width(6).height(6).fill(this.connectionColor).flexShrink(0)
            }
            Text(this.connectionLabel).fontSize(12).fontColor(this.connectionColor)
              .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).flexShrink(1)
          }.flexShrink(1).accessibilityGroup(true)
            .accessibilityText('电脑，' + this.connectionLabel + (this.reconnecting ? '，正在重新连接' : ''))
          if (this.selected(this.headerSession(interactive))) {
            Row({ space: 5 }) {
              AgentShellStatusIcon({ phase: this.headerPhase(interactive), iconSize: 12 })
                .accessibilityLevel('no-hide-descendants')
              Text(agentShellAppearance(this.headerPhase(interactive)).label)
                .fontSize(12).fontColor(agentShellAppearance(this.headerPhase(interactive)).color)
            }.flexShrink(0)
          }
        }.layoutWeight(1)
        if (this.selected(this.headerSession(interactive))) {
          this.modelButton(interactive)
        }
      }.width('100%')
    }.width('100%').padding({ top: 5, bottom: 6 })
  }

  @Builder
  private modelButton(interactive: boolean) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 4 }) {
        Text((interactive && this.modelName) || '模型').fontSize(12).fontColor(ACCENT)
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).flexShrink(1)
        SymbolGlyph($r('sys.symbol.chevron_down')).fontSize(11).fontColor([ACCENT]).flexShrink(0)
      }.constraintSize({ maxWidth: 86 })
    }.height(20).constraintSize({ minWidth: 44 }).padding({ top: 0, bottom: 0, left: 8, right: 8 }).flexShrink(0)
      .backgroundColor(PANEL).borderRadius(6)
      .accessibilityText(interactive && this.modelName ? `模型，${this.modelName}` : '模型')
      .enabled(interactive && this.connected).onClick(() => { this.onOpenModel() })
  }

  private headerPhase(interactive: boolean): string {
    return this.connected ? this.selected(this.headerSession(interactive))?.phase ?? 'unknown' : 'disconnected'
  }

  private agent(sessionId: string): ViewerAgent | undefined {
    const id = this.selected(sessionId)?.agentId
    return this.agents.find(agent => agent.id === id)
  }

  private previewRows(id: string): MessageRow[] {
    const blocks = this.adjacentViews.find(view => view.sessionId === id)?.blocks ?? []
    return conversationRows(blocks, new Map<string, boolean>()).map(row => new MessageRow(id, row, id))
  }

  @Builder
  private adjacentPage() {
    Column() {
      this.chatHeader(false)
      Divider().color(BORDER).strokeWidth(0.5)
      if (this.adjacentViews.some(view => view.sessionId === this.headerSession(false))) {
        List({ space: 8 }) {
          ForEach(this.previewRows(this.headerSession(false)), (row: MessageRow) => {
            ListItem() {
              ConversationMessage({ row: row, agentName: this.agent(this.headerSession(false))?.name ?? '',
                parseDocument: this.parseDocument,
                readAttachment: (source: string): Promise<ViewerAttachment> => this.readAttachment(source, row.previewSessionId) })
            }
          }, (row: MessageRow) => row.key)
        }.width('100%').layoutWeight(1)
          .contentStartOffset(12).contentEndOffset(COMPOSER_GAP).stackFromEnd(true)
        if (!this.adjacentViews.find(view => view.sessionId === this.headerSession(false))?.blocks.length) {
          Text('暂无会话内容').width('100%').fontSize(13).fontColor(SECONDARY)
            .padding({ top: 4, bottom: 4 })
        }
      } else {
        Column() {
          LoadingProgress().width(20).height(20).color(SECONDARY)
        }.layoutWeight(1).width('100%').justifyContent(FlexAlign.Center)
      }
    }.width('100%').height('100%').backgroundColor(BACKGROUND)
      .hitTestBehavior(HitTestMode.None).accessibilityLevel('no-hide-descendants')
      .translate({ x: this.sessionOffset + this.slideDirection * this.sessionWidth })
  }

  @Builder
  private chat() {
    List({ scroller: this.history, space: 8 }) {
      ForEach(this.rows, (row: MessageRow) => {
        ListItem() {
          ConversationMessage({ row: row, agentName: this.agent(this.sessionId)?.name ?? '',
            attachmentStatus: this.attachmentDownloads.get(row.content.id),
            readAttachment: this.readAttachment, parseDocument: this.parseDocument,
            onToggle: (item: ConversationRow): void => { this.toggleFold(item) },
            onOpenAttachment: (rowId: string, source: string): void => { this.openAttachment(rowId, source) },
            onContentReady: (): void => { this.followLatest() } })
        }
      }, (row: MessageRow) => row.key)
    }.width('100%').layoutWeight(1)
      .contentStartOffset(12).contentEndOffset(COMPOSER_GAP).stackFromEnd(true)
      .edgeEffect(EdgeEffect.None).scrollBar(BarState.Auto)
      .onAreaChange((_oldArea: Area, _newArea: Area) => { this.followLatest() })
      .onWillScroll((offset: number, _state: ScrollState, source: ScrollSource) => {
        if (offset !== 0 && (source === ScrollSource.DRAG || source === ScrollSource.OTHER_USER_INPUT ||
          source === ScrollSource.SCROLL_BAR)) this.following = false
      })
      .onScrollStop(() => {
        if (this.history.isAtEnd()) this.following = true
      })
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
        TextInput({ placeholder: '输入消息', text: this.draft, controller: this.composerInput }).layoutWeight(1)
          .fontSize(15).fontColor(TEXT).placeholderColor(SECONDARY).backgroundColor(PANEL)
          .height(46).enterKeyType(EnterKeyType.Send).enabled(!!this.sessionId)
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
          { type: ButtonType.Normal }).height(44)
          .fontSize(14).fontColor('#182143').backgroundColor(ACCENT)
          .enabled(!!this.sessionId && !!this.draft.trim() && this.draft.trim() !== '/' &&
            !this.pendingMessages.includes(this.draft))
          .onClick(() => { this.send() })
      }.width('100%')
    }.width('100%').padding({ top: 4, bottom: 8 })
  }

  build() {
    Stack({ alignContent: Alignment.TopStart }) {
      Column() {
        Stack({ alignContent: Alignment.TopStart }) {
          if (this.slideDirection && this.headerSession(false)) {
            this.adjacentPage()
          }
          Column() {
            this.chatHeader(true)
            Divider().color(BORDER).strokeWidth(0.5)
            this.chat()
            if (this.notice) {
              Row({ space: 10 }) {
                Text(this.notice).fontSize(13).fontColor(SECONDARY).layoutWeight(1)
                if (this.sessionId && this.canRetry) {
                  Button('重试', { type: ButtonType.Normal }).fontSize(13).fontColor(ACCENT)
                    .height(44).backgroundColor(Color.Transparent).onClick(() => { this.onRetry() })
                }
              }.width('100%').padding({ top: 4, bottom: 4 })
            }
          }.width('100%').height('100%').translate({ x: this.sessionOffset })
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
      }.width('100%').height('100%').padding({ left: 16, right: 16 })
        .accessibilityLevel(this.preview ? 'no-hide-descendants' : 'auto')

      if (this.preview) {
        if (isPreviewImage(this.preview.attachment.mime)) {
          ConversationImagePreview({ source: this.preview.attachment.path, onClose: () => { this.preview = null } })
        } else {
          ConversationAttachmentPreview({ attachment: this.preview.attachment, orgSource: this.preview.orgSource,
            parseDocument: this.parseDocument, onClose: () => { this.preview = null } })
        }
      }
    }.width('100%').height('100%').backgroundColor(BACKGROUND)
  }
}
