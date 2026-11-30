import { common } from '@kit.AbilityKit'
import { fileIo, fileUri, picker } from '@kit.CoreFileKit'
import { util } from '@kit.ArkTS'
import { photoAccessHelper } from '@kit.MediaLibraryKit'
import { image } from '@kit.ImageKit'
import { PAGE_BACKGROUND, SURFACE, BORDER, PRIMARY_TEXT, SECONDARY_TEXT, ACCENT,
  ACCENT_TEXT, TITLE_SIZE, BODY_SIZE, META_SIZE, TOUCH_SIZE, PAGE_INSET,
  CONTENT_GAP, ERROR_TEXT, PANEL_RADIUS } from '../components/AppPage'
import { Application, ComputerDevice } from '../app/Application'
import { DraftAttachment, DraftRecord, DraftStore } from '../app/DraftStore'
import { StatusSubscription } from '../workspace/ServiceStatus'
import { AgentShell, AgentShellProject, DraftUploadFile } from 'liblokiworkspace.so'

interface SessionOption {
  id: string
  title: string
}

interface ComposerParams {
  mode: string
  endpointId: string
  sessionId: string
  sessionTitle: string
  text: string
  shareUris: string[]
  sessions: SessionOption[]
  editId: string
}

interface AttachmentItem {
  name: string
  uri: string
  type: string
}

const MAX_PICK_COUNT: number = 9
const MAX_ATTACHMENT_BYTES: number = 2 * 1024 * 1024
const ATTACHMENT_DIRECTORY: string = '/draft-attachments'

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
  const name = slash >= 0 ? uri.substring(slash + 1) : uri
  try {
    return decodeURIComponent(name)
  } catch (_) {
    return name
  }
}

function fileExtension(name: string): string {
  const dot = name.lastIndexOf('.')
  return dot >= 0 ? name.substring(dot) : ''
}

function imageMimeType(name: string): string {
  switch (fileExtension(name).toLowerCase()) {
    case '.png': return 'image/png'
    case '.jpg': return 'image/jpeg'
    case '.jpeg': return 'image/jpeg'
    case '.gif': return 'image/gif'
    case '.webp': return 'image/webp'
    case '.heic': return 'image/heic'
    case '.bmp': return 'image/bmp'
    default: return 'image/*'
  }
}

interface CompressedImage {
  data: ArrayBuffer
  mime: string
}

async function compressAttachmentImage(fd: number): Promise<CompressedImage> {
  const source = image.createImageSource(fd)
  try {
    const info = await source.getImageInfo()
    if (await source.getFrameCount() !== 1) {
      throw new Error('动图超过 2 MiB，请压缩后重新添加')
    }
    const mime = ['image/png', 'image/webp', 'image/gif'].includes(info.mimeType) ||
      info.alphaType === image.AlphaType.PREMUL || info.alphaType === image.AlphaType.UNPREMUL
      ? 'image/png' : 'image/jpeg'
    const packer = image.createImagePacker()
    try {
      const longest = Math.max(info.size.width, info.size.height)
      let previous = 0
      for (const limit of [1800, 1400, 1000, 720, 480]) {
        const edge = Math.min(longest, limit)
        if (edge === previous) continue
        previous = edge
        const scale = edge / longest
        const pixels = await source.createPixelMap({
          desiredSize: {
            width: Math.max(1, Math.round(info.size.width * scale)),
            height: Math.max(1, Math.round(info.size.height * scale))
          }
        })
        try {
          const data = await packer.packToData(pixels, {
            format: mime, quality: 85, bufferSize: 16 * 1024 * 1024
          })
          if (data.byteLength > 0 && data.byteLength <= MAX_ATTACHMENT_BYTES) {
            return { data: data, mime: mime }
          }
        } finally {
          await pixels.release()
        }
      }
    } finally {
      await packer.release()
    }
  } finally {
    await source.release()
  }
  throw new Error('图片压缩后仍超过 2 MiB')
}

function combineDraftText(saved: string, seeded: string): string {
  if (!seeded.trim()) return saved
  if (!saved.trim() || saved.trim() === seeded.trim()) return seeded
  return saved + '\n' + seeded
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
  @State private loading: boolean = true
  @State private importing: boolean = false
  @State private closing: boolean = false
  @State private error: string = ''
  @State private importNotice: string = ''
  @State private editId: string = ''
  @State private attachmentPickerOpen: boolean = false
  private draftStore?: DraftStore
  private loadedDraft?: DraftRecord
  private sharedUris: string[] = []
  private endpointId: string = ''
  private deviceSubscription?: StatusSubscription
  private deviceWatchVersion: number = 0

  async aboutToAppear(): Promise<void> {
    this.readParams()
    const directory = AppStorage.get<string>('lokiDraftDirectory')
    if (directory) {
      this.draftStore = new DraftStore(directory)
      await this.loadDraft()
      await this.importAttachments(this.sharedUris)
    }
    this.loading = false
  }

  private readParams(): void {
    try {
      const raw = AppStorage.get<string>('lokiDraftComposerParams')
      if (!raw) return
      const params = JSON.parse(raw) as ComposerParams
      if (params.mode) this.mode = params.mode
      this.endpointId = params.endpointId || this.application?.selectedEndpointId() || ''
      if (params.sessionId) this.targetSessionId = params.sessionId
      if (params.sessionTitle) this.targetSessionTitle = params.sessionTitle
      if (params.shareUris && Array.isArray(params.shareUris)) {
        this.sharedUris = params.shareUris
      }
      if (params.sessions && Array.isArray(params.sessions)) {
        this.sessions = params.sessions
      }
      if (params.editId) this.editId = params.editId
      if (params.text) this.text = params.text
      AppStorage.setOrCreate('lokiDraftComposerParams', '')
    } catch (_) {
      // 参数解析失败，使用默认值。
    }
  }

  private async loadDraft(): Promise<void> {
    if (!this.draftStore) return
    try {
      const drafts = await this.draftStore.load()
      let draft: DraftRecord | undefined = undefined
      if (this.editId) {
        draft = drafts.find((d: DraftRecord): boolean => d.id === this.editId)
      } else if (this.mode === 'session' && this.targetSessionId) {
        draft = drafts.find((d: DraftRecord): boolean => d.sessionId === this.targetSessionId &&
          (!d.endpointId || d.endpointId === this.endpointId))
      }
      if (!draft) return
      this.loadedDraft = draft
      this.editId = draft.id
      this.text = combineDraftText(draft.text, this.text)
      this.attachments = draft.attachments.map(attachmentItem)
      if (draft.sessionId && !this.targetSessionId) {
        this.targetSessionId = draft.sessionId
        this.targetSessionTitle = draft.sessionTitle
      }
    } catch (_) {
      // 加载草稿失败。
    }
  }

  private async watchDevice(): Promise<void> {
    if (!this.application) return
    const version = ++this.deviceWatchVersion
    try {
      const subscription = await this.application.watchDevices((devices: ComputerDevice[]) => {
        if (version !== this.deviceWatchVersion) return
        const active = devices.find((device: ComputerDevice): boolean => device.active)
        this.deviceOnline = active?.status === 'online' &&
          (!this.endpointId || active.endpoint_id === this.endpointId)
        if (this.mode !== 'share' || !this.deviceOnline || !active) return
        this.endpointId = active.endpoint_id
        const sessions = active.dashboard?.agent_shell_sessions
        if (!sessions) return
        this.sessions = sessions.map((session): SessionOption => ({
          id: session.id, title: session.title || '未命名会话'
        }))
        if (!this.targetSessionId && this.sessions.length > 0) this.selectSession(this.sessions[0])
      }, () => {
        if (version === this.deviceWatchVersion) this.deviceOnline = false
      })
      if (version === this.deviceWatchVersion) {
        this.deviceSubscription = subscription
      } else {
        subscription.cancel()
      }
    } catch (_) {
      if (version === this.deviceWatchVersion) this.deviceOnline = false
    }
  }

  onPageShow(): void {
    this.watchDevice()
  }

  onPageHide(): void {
    this.deviceWatchVersion += 1
    this.deviceSubscription?.cancel()
    this.deviceSubscription = undefined
    this.deviceOnline = false
  }

  aboutToDisappear(): void {
    this.onPageHide()
  }

  onBackPress(): boolean {
    if (this.attachmentPickerOpen || this.sessionPickerOpen) {
      this.attachmentPickerOpen = false
      this.sessionPickerOpen = false
    } else {
      this.handleClose()
    }
    return true
  }

  private async saveDraft(): Promise<void> {
    if (!this.draftStore) return
    if (!this.text.trim() && this.attachments.length === 0) return
    const id = this.ensureDraftId()
    if (!id) return
    const record: DraftRecord = {
      id: id,
      text: this.text,
      attachments: this.attachments.map(draftAttachment),
      sessionId: this.targetSessionId,
      endpointId: this.endpointId,
      sessionTitle: this.targetSessionTitle,
      createdAt: this.loadedDraft && this.loadedDraft.id === id ? this.loadedDraft.createdAt : Date.now(),
      updatedAt: Date.now()
    }
    await this.draftStore.save(record)
  }

  private async sendMessage(): Promise<void> {
    if (!this.canSend() || !this.application) return
    this.sending = true
    this.error = ''
    try {
      const workspace = await this.application.workspace.open()
      const endpointId = this.application.selectedEndpointId()
      if (!endpointId || (this.endpointId && endpointId !== this.endpointId)) throw new Error('电脑未连接')
      this.endpointId = endpointId
      const shell = workspace.openAgentShell()
      if (this.targetSessionId === '__new__') {
        const sessionId = await this.createSession(shell, endpointId)
        this.selectSession({ id: sessionId, title: this.targetSessionTitle })
      }
      await this.saveDraft()
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext
      const files = this.attachments.map((item: AttachmentItem): DraftUploadFile => ({
        name: item.name,
        path: item.uri.startsWith('/') ? item.uri : new fileUri.FileUri(item.uri).path
      }))
      await shell.sendDraft(context.cacheDir, endpointId, this.targetSessionId, this.text, files)
    } catch (error) {
      this.sending = false
      this.error = error instanceof Error ? error.message : '发送失败，请重试'
      return
    }
    try {
      await this.draftStore?.remove(this.editId)
      this.removeDraftDirectory(this.editId)
    } finally {
      this.closePage()
    }
  }

  private async createSession(shell: AgentShell, endpointId: string): Promise<string> {
    const projects = await new Promise<AgentShellProject[]>((resolve, reject) => {
      shell.listProjects(endpointId, resolve, reject)
    })
    const agents = await shell.listAgents(endpointId)
    if (!projects.length || !agents.length) {
      throw new Error('没有可用的项目或 Agent')
    }
    return new Promise<string>((resolve, reject) => {
      shell.createSession(endpointId, projects[0].id, agents[0].id, null, resolve, reject)
    })
  }

  private closePage(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    context.terminateSelf()
  }

  private async handleClose(): Promise<void> {
    if (this.busy()) return
    this.closing = true
    try {
      if (this.attachments.length > 0 || (this.mode === 'share' && this.text.trim())) {
        await this.saveDraft()
      } else {
        if (this.editId.length > 0 && this.draftStore) {
          await this.draftStore.remove(this.editId)
          this.removeDraftDirectory(this.editId)
        }
        if (this.mode === 'session') {
          AppStorage.setOrCreate('lokiDraftReturnText',
            JSON.stringify([this.endpointId, this.targetSessionId, this.text]))
        }
      }
      this.closePage()
    } catch (_) {
      this.closing = false
      this.error = '保存草稿失败，请重试'
    }
  }

  private selectSession(session: SessionOption): void {
    this.targetSessionId = session.id
    this.targetSessionTitle = session.title
    this.sessionPickerOpen = false
  }

  private newSession(): void {
    this.targetSessionId = '__new__'
    this.targetSessionTitle = '新建会话'
    this.sessionPickerOpen = false
  }

  private busy(): boolean {
    return this.loading || this.importing || this.sending || this.closing
  }

  private canSend(): boolean {
    return this.deviceOnline && !this.busy() && this.targetSessionId.length > 0 &&
      (this.text.trim().length > 0 || this.attachments.length > 0)
  }

  private sendLabel(): string {
    if (!this.deviceOnline) return '电脑未连接'
    if (this.sending) return '发送中...'
    return '发送'
  }

  private removeAttachment(index: number): void {
    this.attachments = this.attachments.filter((_: AttachmentItem, i: number) => i !== index)
  }

  private async pickImages(): Promise<void> {
    this.attachmentPickerOpen = false
    try {
      const photoPicker = new photoAccessHelper.PhotoViewPicker()
      const result = await photoPicker.select({
        MIMEType: photoAccessHelper.PhotoViewMIMETypes.IMAGE_TYPE,
        maxSelectNumber: MAX_PICK_COUNT
      })
      await this.importAttachments(result.photoUris, true)
    } catch (_) {
      // 取消选择或读取失败，保留已有附件。
    }
  }

  private async pickFiles(): Promise<void> {
    this.attachmentPickerOpen = false
    try {
      const documentPicker = new picker.DocumentViewPicker()
      const uris = await documentPicker.select({ maxSelectNumber: MAX_PICK_COUNT })
      await this.importAttachments(uris)
    } catch (_) {
      // 取消选择或读取失败，保留已有附件。
    }
  }

  private async importAttachments(uris: string[], fromPhotos: boolean = false): Promise<void> {
    if (!uris.length) return
    this.importing = true
    this.error = ''
    this.importNotice = ''
    let compressed = 0
    try {
      for (const uri of uris) {
        try {
          if (await this.importAttachment(uri, fromPhotos)) compressed += 1
        } catch (error) {
          const message = error instanceof Error ? error.message : '无法添加附件'
          const detail = fileName(uri) + '：' + message
          this.error = this.error ? this.error + '\n' + detail : detail
        }
      }
    } finally {
      this.importing = false
      if (compressed > 0) this.importNotice = '已压缩 ' + compressed + ' 张超限图片'
    }
  }

  private ensureDraftId(): string {
    if (this.editId.length > 0) return this.editId
    if (!this.draftStore) return ''
    this.editId = this.draftStore.create(this.text, [], this.targetSessionId, this.targetSessionTitle).id
    return this.editId
  }

  private draftDirectory(id: string): string {
    const directory = AppStorage.get<string>('lokiDraftDirectory')
    return directory && /^d[a-z0-9]{16}$/.test(id) ? directory + ATTACHMENT_DIRECTORY + '/' + id : ''
  }

  private removeDraftDirectory(id: string): void {
    const directory = this.draftDirectory(id)
    if (!directory) return
    try {
      if (!fileIo.accessSync(directory)) return
      const names: string[] = fileIo.listFileSync(directory)
      for (const name of names) {
        fileIo.unlinkSync(directory + '/' + name)
      }
      fileIo.rmdirSync(directory)
    } catch (_) {
      // 清理草稿目录失败时忽略，保留文件。
    }
  }

  private async importAttachment(uri: string, fromPhotos: boolean): Promise<boolean> {
    const directory = AppStorage.get<string>('lokiDraftDirectory')
    if (!directory) throw new Error('草稿目录无效')
    const id = this.ensureDraftId()
    if (!id) throw new Error('无法创建草稿')
    const original = fileName(uri)
    let name = original.length > 0 ? original : 'attachment'
    const mime = imageMimeType(name)
    let type = fromPhotos || mime !== 'image/*' ? mime : 'application/octet-stream'
    let compressed = false
    const storeDirectory = this.draftDirectory(id)
    if (!storeDirectory) throw new Error('草稿目录无效')
    const root = directory + ATTACHMENT_DIRECTORY
    if (!fileIo.accessSync(root)) fileIo.mkdirSync(root)
    if (!fileIo.accessSync(storeDirectory)) fileIo.mkdirSync(storeDirectory)
    const target = storeDirectory + '/' + util.generateRandomUUID()
    const source = fileIo.openSync(uri, fileIo.OpenMode.READ_ONLY)
    try {
      const stat = fileIo.statSync(source.fd)
      if (!stat.isFile()) throw new Error('附件须为常规文件')
      if (stat.size <= MAX_ATTACHMENT_BYTES) {
        await fileIo.copyFile(source.fd, target)
      } else {
        if (!isImageType(type)) throw new Error('文件超过 2 MiB，请压缩或分割后重新添加')
        const result = await compressAttachmentImage(source.fd)
        const output = fileIo.openSync(target, fileIo.OpenMode.CREATE | fileIo.OpenMode.WRITE_ONLY)
        try {
          if (fileIo.writeSync(output.fd, result.data) !== result.data.byteLength) {
            throw new Error('无法保存压缩图片')
          }
        } finally {
          fileIo.closeSync(output)
        }
        const extension = fileExtension(name)
        type = result.mime
        name = name.substring(0, name.length - extension.length) + (type === 'image/png' ? '.png' : '.jpg')
        compressed = true
      }
      if (fileIo.statSync(target).size > MAX_ATTACHMENT_BYTES) {
        throw new Error('文件超过 2 MiB，请压缩后重新添加')
      }
    } catch (error) {
      try {
        if (fileIo.accessSync(target)) fileIo.unlinkSync(target)
      } catch (_) {
        // 草稿目录将在关闭时统一清理。
      }
      throw new Error(error instanceof Error ? error.message : '无法添加附件')
    } finally {
      fileIo.closeSync(source)
    }
    const item: AttachmentItem = { name: name, uri: target, type: type }
    const next = this.attachments.slice()
    next.push(item)
    this.attachments = next
    return compressed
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
      if (this.attachmentPickerOpen) {
        this.attachmentPickerSheet()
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
      .enabled(!this.busy())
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
        .enabled(!this.busy())
        .onChange((value: string) => {
          this.text = value
        })
    }
    .width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET, top: PAGE_INSET })
  }

  @Builder
  private attachmentArea() {
    Column({ space: CONTENT_GAP }) {
      if (this.attachments.length > 0) {
        Scroll() {
          Row({ space: 10 }) {
            ForEach(this.attachments, (item: AttachmentItem, index: number) => {
              if (isImageType(item.type)) {
                Stack({ alignContent: Alignment.TopEnd }) {
                  Image(item.uri.startsWith('/') ? fileUri.getUriFromPath(item.uri) : item.uri)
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
      Row() {
        Button({ type: ButtonType.Normal }) {
          Row({ space: 6 }) {
            SymbolGlyph($r('sys.symbol.paperclip')).fontSize(14).fontColor([ACCENT])
            Text('添加附件').fontSize(META_SIZE).fontColor(ACCENT)
          }
        }
        .padding({ left: 12, right: 12, top: 7, bottom: 7 })
        .backgroundColor(SURFACE).borderRadius(8).border({ width: 0.5, color: BORDER })
        .enabled(!this.busy())
        .onClick(() => { this.attachmentPickerOpen = true })
      }
      .width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET })
    }
    .width('100%').padding({ top: CONTENT_GAP })
  }

  @Builder
  private bottomBar() {
    Column() {
      if (this.importNotice) {
        Text(this.importNotice).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
      }
      if (this.error) {
        Text(this.error).fontSize(META_SIZE).fontColor(ERROR_TEXT)
      }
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
  private attachmentPickerSheet() {
    Stack() {
      Column()
        .width('100%').height('100%')
        .onClick(() => { this.attachmentPickerOpen = false })

      Column() {
        Row() {
          Text('添加附件').fontSize(BODY_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          Blank()
          Button({ type: ButtonType.Normal }) {
            SymbolGlyph($r('sys.symbol.xmark')).fontSize(16).fontColor([SECONDARY_TEXT])
          }
          .width(TOUCH_SIZE).height(TOUCH_SIZE).padding(0).backgroundColor(Color.Transparent)
          .onClick(() => { this.attachmentPickerOpen = false })
        }
        .width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET, top: 8, bottom: 4 })

        Button({ type: ButtonType.Normal }) {
          Row({ space: 10 }) {
            SymbolGlyph($r('sys.symbol.picture')).fontSize(16).fontColor([PRIMARY_TEXT])
            Text('图片').fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
          }.width('100%')
        }
        .width('100%').height(TOUCH_SIZE).padding({ left: PAGE_INSET, right: PAGE_INSET })
        .backgroundColor(Color.Transparent)
        .onClick(() => { this.pickImages() })

        Button({ type: ButtonType.Normal }) {
          Row({ space: 10 }) {
            SymbolGlyph($r('sys.symbol.doc')).fontSize(16).fontColor([PRIMARY_TEXT])
            Text('文件').fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
          }.width('100%')
        }
        .width('100%').height(TOUCH_SIZE).padding({ left: PAGE_INSET, right: PAGE_INSET })
        .backgroundColor(Color.Transparent)
        .onClick(() => { this.pickFiles() })
      }
      .width('100%').backgroundColor(SURFACE)
      .borderRadius({ topLeft: 16, topRight: 16 })
    }
    .width('100%').height('100%').position({ x: 0, y: 0 })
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
