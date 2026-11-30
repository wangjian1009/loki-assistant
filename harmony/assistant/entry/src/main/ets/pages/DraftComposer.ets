import { common } from '@kit.AbilityKit'
import { PAGE_BACKGROUND, SURFACE, BORDER, PRIMARY_TEXT, SECONDARY_TEXT, ACCENT,
  ACCENT_TEXT, TITLE_SIZE, BODY_SIZE, META_SIZE, TOUCH_SIZE, PAGE_INSET,
  CONTENT_GAP, PANEL_RADIUS } from '../components/AppPage'
import { Application } from '../app/Application'
import { DraftAttachment, DraftRecord, DraftStore } from '../app/DraftStore'

interface SessionOption {
  id: string
  title: string
}

interface ComposerParams {
  mode: string
  sessionId: string
  sessionTitle: string
  shareUris: string[]
  sessions: SessionOption[]
  editId: string
}

interface AttachmentItem {
  name: string
  uri: string
  type: string
}

function attachmentItem(a: DraftAttachment): AttachmentItem {
  return { name: a.name, uri: a.uri, type: a.type }
}

function draftAttachment(a: AttachmentItem): DraftAttachment {
  return { name: a.name, uri: a.uri, type: a.type }
}

function isImageType(mime: string): boolean {
  return mime.startsWith('image/')
}

function fileName(uri: string): string {
  const slash = uri.lastIndexOf('/')
  return slash >= 0 ? uri.substring(slash + 1) : uri
}

function fileExtension(name: string): string {
  const dot = name.lastIndexOf('.')
  return dot >= 0 ? name.substring(dot) : ''
}

@Entry
@Component
struct DraftComposer {
  @StorageLink('lokiApplication') application: Application | undefined = undefined
  @State private text: string = ''
  @State private attachments: AttachmentItem[] = []
  @State private mode: string = 'share'
  @State private targetSessionId: string = ''
  @State private targetSessionTitle: string = ''
  @State private sessions: SessionOption[] = []
  @State private sessionPickerOpen: boolean = false
  @State private deviceOnline: boolean = false
  @State private sending: boolean = false
  @State private editId: string = ''
  @State private dirty: boolean = false
  private draftStore?: DraftStore
  private loadedDraft?: DraftRecord
  private paramsRead: boolean = false

  aboutToAppear(): void {
    this.readParams()
    const directory = AppStorage.get<string>('lokiDraftDirectory')
    if (directory) {
      this.draftStore = new DraftStore(directory)
      this.loadDraftIfEditing()
    }
  }

  private readParams(): void {
    if (this.paramsRead) return
    this.paramsRead = true
    try {
      const raw = AppStorage.get<string>('lokiDraftComposerParams')
      if (!raw) return
      const params = JSON.parse(raw) as ComposerParams
      if (params.mode) this.mode = params.mode
      if (params.sessionId) this.targetSessionId = params.sessionId
      if (params.sessionTitle) this.targetSessionTitle = params.sessionTitle
      if (params.shareUris && Array.isArray(params.shareUris)) {
        for (const uri of params.shareUris) {
          this.attachments.push({ name: fileName(uri), uri: uri, type: 'image/*' })
        }
      }
      if (params.sessions && Array.isArray(params.sessions)) {
        this.sessions = params.sessions
      }
      if (params.editId) this.editId = params.editId
      AppStorage.setOrCreate('lokiDraftComposerParams', '')
    } catch (_) {
      // 参数解析失败，使用默认值。
    }
  }

  private async loadDraftIfEditing(): Promise<void> {
    if (!this.editId || !this.draftStore) return
    try {
      const drafts = await this.draftStore.load()
      const draft = drafts.find((d: DraftRecord) => d.id === this.editId)
      if (draft) {
        this.loadedDraft = draft
        this.text = draft.text
        this.attachments = draft.attachments.map(attachmentItem)
        if (draft.sessionId && !this.targetSessionId) {
          this.targetSessionId = draft.sessionId
          this.targetSessionTitle = draft.sessionTitle
        }
      }
    } catch (_) {
      // 加载草稿失败。
    }
  }

  private async refreshDeviceStatus(): Promise<void> {
    if (!this.application) return
    try {
      const endpointId = this.application.selectedEndpointId()
      this.deviceOnline = endpointId.length > 0
    } catch (_) {
      this.deviceOnline = false
    }
  }

  onPageShow(): void {
    this.readParams()
    this.refreshDeviceStatus()
  }

  private async saveDraft(): Promise<void> {
    if (!this.draftStore) return
    if (!this.text.trim() && this.attachments.length === 0) return
    let record: DraftRecord
    if (this.loadedDraft && this.loadedDraft.id === this.editId) {
      record = {
        id: this.loadedDraft.id,
        text: this.text,
        attachments: this.attachments.map(draftAttachment),
        sessionId: this.targetSessionId,
        sessionTitle: this.targetSessionTitle,
        createdAt: this.loadedDraft.createdAt,
        updatedAt: Date.now()
      }
    } else {
      record = this.draftStore.create(this.text, this.attachments.map(draftAttachment),
        this.targetSessionId, this.targetSessionTitle)
    }
    await this.draftStore.save(record)
    this.editId = record.id
    this.dirty = false
  }

  private async sendMessage(): Promise<void> {
    if (!this.deviceOnline || this.sending) return
    if (this.targetSessionId === '__new__') {
      await this.createAndSend()
      return
    }
    const sessionId = this.targetSessionId
    if (!sessionId) return
    this.sending = true
    try {
      if (!this.application) return
      const workspace = await this.application.workspace.open()
      const endpointId = this.application.selectedEndpointId()
      if (!endpointId) {
        this.sending = false
        return
      }
      const shell = workspace.openAgentShell()
      const text = this.buildMessageText()
      await shell.sendMessage(sessionId, text)
      await this.draftStore?.remove(this.editId)
      this.sending = false
      this.closePage()
    } catch (_) {
      this.sending = false
    }
  }

  private async createAndSend(): Promise<void> {
    this.sending = true
    try {
      if (!this.application) return
      const workspace = await this.application.workspace.open()
      const endpointId = this.application.selectedEndpointId()
      if (!endpointId) {
        this.sending = false
        return
      }
      const shell = workspace.openAgentShell()

      const projects = await new Promise<Object[]>((resolve, reject) => {
        shell.listProjects(endpointId, (result: Object[]) => { resolve(result) },
          (error: Object) => { reject(error) })
      })
      const agents = await shell.listAgents(endpointId)

      if (!projects || projects.length === 0 || !agents || agents.length === 0) {
        this.sending = false
        return
      }

      const project = projects[0] as Record<string, string>
      const agent = agents[0]
      const text = this.buildMessageText()

      shell.createSession(endpointId, project.id, agent.id, null,
        async (sessionId: string) => {
          await shell.sendMessage(sessionId, text)
          await this.draftStore?.remove(this.editId)
          this.sending = false
          this.closePage()
        },
        (_error: Object) => {
          this.sending = false
        })
    } catch (_) {
      this.sending = false
    }
  }

  private buildMessageText(): string {
    let msg = this.text
    if (this.attachments.length > 0) {
      const names = this.attachments.map(a => a.name).join(', ')
      msg = msg ? msg + '\n\n[附件: ' + names + ']' : '[附件: ' + names + ']'
    }
    return msg
  }

  private closePage(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    context.terminateSelf()
  }

  private async handleClose(): Promise<void> {
    if (this.text.trim() || this.attachments.length > 0) {
      await this.saveDraft()
    }
    this.closePage()
  }

  private selectSession(session: SessionOption): void {
    this.targetSessionId = session.id
    this.targetSessionTitle = session.title
    this.sessionPickerOpen = false
    this.dirty = true
  }

  private newSession(): void {
    this.targetSessionId = '__new__'
    this.targetSessionTitle = '新建会话'
    this.sessionPickerOpen = false
    this.dirty = true
  }

  private canSend(): boolean {
    if (!this.deviceOnline || this.sending) return false
    if (this.text.trim().length === 0 && this.attachments.length === 0) return false
    if (this.targetSessionId.length === 0) return false
    return true
  }

  private sendLabel(): string {
    if (!this.deviceOnline) return '电脑未连接'
    if (this.sending) return '发送中...'
    return '发送'
  }

  private removeAttachment(index: number): void {
    this.attachments = this.attachments.filter((_: AttachmentItem, i: number) => i !== index)
    this.dirty = true
  }

  build() {
    Stack() {
      Column() {
        this.navBar()
        Divider().color(BORDER).strokeWidth(0.5)
        this.editorArea()
        this.attachmentArea()
        Blank()
        this.bottomBar()
      }
      .width('100%').height('100%').backgroundColor(PAGE_BACKGROUND)
      .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT], [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM])

      if (this.sessionPickerOpen) {
        this.sessionPickerSheet()
      }
    }
    .width('100%').height('100%')
  }

  @Builder
  private navBar() {
    Row() {
      Button({ type: ButtonType.Normal }) {
        SymbolGlyph($r('sys.symbol.xmark')).fontSize(18).fontColor([ACCENT])
      }
      .width(TOUCH_SIZE).height(TOUCH_SIZE).padding(0).borderRadius(PANEL_RADIUS)
      .backgroundColor(Color.Transparent)
      .onClick(() => { this.handleClose() })

      Column() {
        if (this.mode === 'share') {
          Text('草稿').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          Button({ type: ButtonType.Normal }) {
            Row({ space: 4 }) {
              Text(this.targetSessionTitle || '选择会话')
                .fontSize(TITLE_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
                .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
              SymbolGlyph($r('sys.symbol.chevron_down')).fontSize(12).fontColor([SECONDARY_TEXT])
            }
          }
          .padding(0).backgroundColor(Color.Transparent)
          .onClick(() => { this.sessionPickerOpen = true })
        } else {
          Text('发送到').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          Text(this.targetSessionTitle || '会话')
            .fontSize(TITLE_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
            .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
        }
      }
      .alignItems(HorizontalAlign.Start).layoutWeight(1).margin({ left: 4 })
    }
    .width('100%').padding({ left: 4, right: PAGE_INSET, top: 4, bottom: 4 })
    .constraintSize({ minHeight: 52 })
  }

  @Builder
  private editorArea() {
    Column() {
      TextArea({ text: this.text, placeholder: '输入任务规划...' })
        .fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).placeholderColor(SECONDARY_TEXT)
        .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS)
        .border({ width: 0.5, color: BORDER })
        .padding(PAGE_INSET).constraintSize({ minHeight: 88, maxHeight: 280 })
        .onChange((value: string) => {
          this.text = value
          this.dirty = true
        })
    }
    .width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET, top: PAGE_INSET })
  }

  @Builder
  private attachmentArea() {
    Column() {
      if (this.attachments.length > 0) {
        Scroll() {
          Row({ space: 10 }) {
            ForEach(this.attachments, (item: AttachmentItem, index: number) => {
              if (isImageType(item.type)) {
                Stack({ alignContent: Alignment.TopEnd }) {
                  Image(item.uri)
                    .width(72).height(72).borderRadius(10)
                    .objectFit(ImageFit.Cover)
                    .border({ width: 0.5, color: BORDER })
                  Button({ type: ButtonType.Normal }) {
                    SymbolGlyph($r('sys.symbol.xmark')).fontSize(10).fontColor([PRIMARY_TEXT])
                  }
                  .width(20).height(20).borderRadius(10).padding(0)
                  .backgroundColor('#303744')
                  .position({ x: -4, y: -4 })
                  .onClick(() => { this.removeAttachment(index) })
                }
              } else {
                Row({ space: 6 }) {
                  SymbolGlyph($r('sys.symbol.doc')).fontSize(16).fontColor([SECONDARY_TEXT])
                  Column() {
                    Text(item.name).fontSize(META_SIZE).fontColor(PRIMARY_TEXT)
                      .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
                    Text(fileExtension(item.name)).fontSize(10).fontColor(SECONDARY_TEXT)
                  }
                  Button({ type: ButtonType.Normal }) {
                    SymbolGlyph($r('sys.symbol.xmark')).fontSize(10).fontColor([SECONDARY_TEXT])
                  }
                  .width(20).height(20).padding(0).backgroundColor(Color.Transparent)
                  .onClick(() => { this.removeAttachment(index) })
                }
                .padding({ left: 10, right: 6, top: 8, bottom: 8 }).borderRadius(8)
                .backgroundColor(SURFACE).border({ width: 0.5, color: BORDER })
                .constraintSize({ maxWidth: 180 })
              }
            })
          }
          .padding({ left: PAGE_INSET, right: PAGE_INSET })
        }
        .scrollable(ScrollDirection.Horizontal).scrollBar(BarState.Off)
      }
    }
    .width('100%').padding({ top: CONTENT_GAP })
  }

  @Builder
  private bottomBar() {
    Column() {
      Divider().color(BORDER).strokeWidth(0.5)
      Button({ type: ButtonType.Normal }) {
        Text(this.sendLabel()).fontSize(BODY_SIZE).fontWeight(FontWeight.Medium)
      }
      .width('100%').height(48).borderRadius(PANEL_RADIUS)
      .backgroundColor(this.canSend() ? ACCENT : SURFACE)
      .fontColor(this.canSend() ? ACCENT_TEXT : SECONDARY_TEXT)
      .enabled(this.canSend())
      .onClick(() => { this.sendMessage() })
    }
    .width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET, top: CONTENT_GAP, bottom: PAGE_INSET })
  }

  @Builder
  private sessionPickerSheet() {
    Stack() {
      Column()
        .width('100%').height('100%')
        .onClick(() => { this.sessionPickerOpen = false })

      Column() {
        Row() {
          Text('发送到').fontSize(BODY_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          Blank()
          Button({ type: ButtonType.Normal }) {
            SymbolGlyph($r('sys.symbol.xmark')).fontSize(16).fontColor([SECONDARY_TEXT])
          }
          .width(TOUCH_SIZE).height(TOUCH_SIZE).padding(0).backgroundColor(Color.Transparent)
          .onClick(() => { this.sessionPickerOpen = false })
        }
        .width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET, top: 8, bottom: 4 })

        Button({ type: ButtonType.Normal }) {
          Row({ space: 8 }) {
            SymbolGlyph($r('sys.symbol.plus')).fontSize(16).fontColor([ACCENT])
            Text('新建会话').fontSize(BODY_SIZE).fontColor(ACCENT)
          }.width('100%')
        }
        .width('100%').height(TOUCH_SIZE).padding({ left: PAGE_INSET, right: PAGE_INSET })
        .backgroundColor(Color.Transparent)
        .onClick(() => { this.newSession() })

        if (this.sessions.length > 0) {
          Divider().color(BORDER).strokeWidth(0.5).margin({ top: 4, bottom: 4 })
        }

        Scroll() {
          Column({ space: 2 }) {
            ForEach(this.sessions, (session: SessionOption) => {
              Button({ type: ButtonType.Normal }) {
                Row({ space: 10 }) {
                  Text(session.title || '未命名会话').fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
                    .layoutWeight(1).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
                  if (session.id === this.targetSessionId) {
                    SymbolGlyph($r('sys.symbol.checkmark')).fontSize(14).fontColor([ACCENT])
                  }
                }.width('100%')
              }
              .width('100%').height(TOUCH_SIZE).padding({ left: PAGE_INSET, right: PAGE_INSET })
              .backgroundColor(session.id === this.targetSessionId ? '#282F42' : Color.Transparent)
              .borderRadius(8)
              .onClick(() => { this.selectSession(session) })
            })
          }.width('100%')
        }
        .layoutWeight(1).scrollBar(BarState.Off)
      }
      .width('100%').backgroundColor(SURFACE)
      .borderRadius({ topLeft: 16, topRight: 16 })
      .constraintSize({ maxHeight: '60%' })
    }
    .width('100%').height('100%').position({ x: 0, y: 0 })
  }
}
