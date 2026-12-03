import { common } from '@kit.AbilityKit'
import { fileIo, fileUri, picker } from '@kit.CoreFileKit'
import { util } from '@kit.ArkTS'
import { photoAccessHelper } from '@kit.MediaLibraryKit'
import { image } from '@kit.ImageKit'
import { PAGE_BACKGROUND, SURFACE, BORDER, PRIMARY_TEXT, SECONDARY_TEXT, ACCENT,
  ACCENT_TEXT, TITLE_SIZE, BODY_SIZE, META_SIZE, TOUCH_SIZE, PAGE_INSET,
  CONTENT_GAP, ERROR_TEXT, PANEL_RADIUS, ComputerConnection } from 'app_ui'
import { AgentViewerDeviceSubscription, AgentViewerHost } from '../AgentViewerHost'
import { DraftAttachment, DraftRecord, DraftStore } from '../DraftStore'
import { DraftUploadFile } from 'liblokiworkspace.so'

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
  shareImageUris: string[]
  shareText: string
  shareError: string
  editId: string
}

interface AttachmentItem {
  name: string
  uri: string
  type: string
}

const MAX_PICK_COUNT: number = 9
const MAX_ATTACHMENT_BYTES: number = 2 * 1024 * 1024
const IMAGE_TILE_SIZE: number = 72
const IMAGE_TILE_RADIUS: number = 10
const COMPOSER_HEIGHT: number = 46
const COMPOSER_RADIUS: number = 14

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
  let source: image.ImageSource | undefined
  try {
    source = image.createImageSource(fd)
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
  } catch (error) {
    throw new Error((error as Error).message || '无法压缩图片')
  } finally {
    await source?.release()
  }
  throw new Error('图片压缩后仍超过 2 MiB')
}

@Component
export struct DraftComposer {
  composerParams: string = ''
  onClose: (text?: string) => void = () => {}
  onCreateSession: (endpointId: string, send: (sessionId: string) => Promise<void>) => boolean = () => false
  onSentToNewSession: (sessionId: string) => void = () => {}
  @Prop @Watch('handleBack') backRequest: number = 0
  @Prop @Watch('foregroundChanged') presented: boolean = true
  @StorageLink('lokiAgentViewerForeground') @Watch('foregroundChanged') private foreground: boolean = true
  @State private text: string = ''
  @State private attachments: AttachmentItem[] = []
  @State private drafts: DraftRecord[] = []
  @State private historyIndex: number = -1
  private readonly historySwiper: SwiperController = new SwiperController()
  private unsavedDraftId: string = ''
  private returnText: boolean = false
  private clearSourceText: boolean = false
  @State private targetSessionId: string = ''
  @State private targetSessionTitle: string = ''
  @State private sessions: SessionOption[] = []
  @State private sessionPickerOpen: boolean = false
  private createdSessionId: string = ''
  private sourceSessionId: string = ''
  private sourceSessionTitle: string = ''
  @State private deviceStatus: string = 'checking'
  @State private deviceReconnecting: boolean = false
  @State private deviceDetail: string = ''
  @State private sending: boolean = false
  @State private loading: boolean = true
  @State private picking: boolean = false
  @State private importing: boolean = false
  @State private closing: boolean = false
  @State private error: string = ''
  @State private importNotice: string = ''
  @State private editId: string = ''
  private draftStore?: DraftStore
  private loadedDraft?: DraftRecord
  private shareMode: boolean = false
  private sharedUris: string[] = []
  private sharedImageUris: string[] = []
  private shareError: string = ''
  private host?: AgentViewerHost
  private endpointId: string = ''
  private activeEndpointId: string = ''
  private watching: boolean = false
  private deviceSubscription?: AgentViewerDeviceSubscription
  private deviceWatchVersion: number = 0

  async aboutToAppear(): Promise<void> {
    this.host = AppStorage.get<AgentViewerHost>('lokiAgentViewerHost')
    const fromSession = this.readParams()
    this.foregroundChanged()
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext | undefined
    const directory = context?.filesDir
    if (directory) {
      this.draftStore = new DraftStore(directory)
      try {
        this.drafts = this.draftStore.load()
        const draft = this.editId ? this.drafts.find((item: DraftRecord): boolean => item.id === this.editId) :
          fromSession && !this.returnText ? this.drafts[0] : undefined
        if (draft) {
          this.openDraft(draft)
        } else if (this.drafts.length && (this.returnText || this.sharedUris.length || (this.shareMode && this.text))) {
          // 给新编辑内容预留稳定的分页 ID，首次保存时继续使用同一个页面。
          const pending = this.draftStore.create('', [])
          this.drafts = [pending, ...this.drafts]
          this.editId = pending.id
          this.unsavedDraftId = pending.id
          this.historyIndex = 0
        }
      } catch (_) {
        this.error = '读取草稿失败，请重试'
      }
      await this.importAttachments(this.sharedUris, false, this.sharedImageUris)
    }
    if (this.shareError) this.error = [this.error, this.shareError].filter(message => !!message).join('\n')
    if (this.shareMode && !this.sharedUris.length && !this.text && !this.error) {
      this.error = '未收到分享内容'
    }
    this.loading = false
  }

  private readParams(): boolean {
    try {
      if (!this.composerParams) return false
      const params = JSON.parse(this.composerParams) as ComposerParams
      this.endpointId = params.endpointId || ''
      if (params.mode === 'share') {
        this.shareMode = true
        this.sharedUris = Array.isArray(params.shareUris) ? params.shareUris : []
        this.sharedImageUris = Array.isArray(params.shareImageUris) ? params.shareImageUris : []
        this.text = params.shareText || ''
        this.shareError = params.shareError || ''
        return false
      }
      if (params.sessionId) this.targetSessionId = params.sessionId
      if (params.sessionTitle) this.targetSessionTitle = params.sessionTitle
      this.sourceSessionId = this.targetSessionId
      this.sourceSessionTitle = this.targetSessionTitle
      if (params.editId) this.editId = params.editId
      this.text = params.text || ''
      const fromSession = params.mode === 'session'
      this.returnText = fromSession && !this.editId && !!this.text.trim()
      return fromSession
    } catch (_) {
      return false
    }
  }

  private openDraft(draft: DraftRecord): void {
    this.loadedDraft = draft.id === this.unsavedDraftId ? undefined : draft
    this.historyIndex = this.drafts.findIndex((item: DraftRecord): boolean => item.id === draft.id)
    this.editId = draft.id
    this.text = draft.text
    this.attachments = draft.attachments.map(attachmentItem)
    this.returnText = false
    this.error = ''
    this.importNotice = ''
    this.targetSessionId = draft.targetSessionId || this.sourceSessionId || this.sessions[0]?.id || ''
    this.createdSessionId = draft.createdSessionId ?? ''
    this.updateTargetTitle()
  }

  private updateTargetTitle(): void {
    this.targetSessionTitle = this.targetSessionId === '__new__' ? '新建会话' :
      this.sessions.find(session => session.id === this.targetSessionId)?.title ??
        (this.targetSessionId === this.sourceSessionId ? this.sourceSessionTitle : '目标会话')
  }

  private notifyDraftsChanged(): void {
    const revision = AppStorage.get<number>('lokiDraftsRevision') ?? 0
    AppStorage.setOrCreate('lokiDraftsRevision', revision + 1)
  }

  private async watchDevice(): Promise<void> {
    if (this.watching) return
    if (!this.host) {
      this.deviceStatus = 'unavailable'
      return
    }
    this.watching = true
    const version = ++this.deviceWatchVersion
    try {
      const subscription = await this.host.watchDevice(active => {
        if (version !== this.deviceWatchVersion) return
        this.activeEndpointId = active?.endpointId ?? ''
        const matchesTarget = !this.endpointId || this.endpointId === this.activeEndpointId
        this.deviceStatus = !active ? 'no_device' : matchesTarget ? active.status : 'different_device'
        this.deviceReconnecting = matchesTarget && (active?.reconnecting ?? false)
        this.deviceDetail = matchesTarget ? active?.detail ?? '' : ''
        if (this.deviceStatus !== 'online' || !active) return
        this.endpointId = active.endpointId
        const sessions = active.sessions
        if (!sessions) return
        this.sessions = sessions.map((session): SessionOption => ({
          id: session.id, title: session.title || '未命名会话'
        }))
        if (!this.targetSessionId && this.sessions.length > 0) this.selectSession(this.sessions[0])
        else this.updateTargetTitle()
      }, (message: string) => {
        if (version === this.deviceWatchVersion) this.connectionFailed(message)
      })
      if (version === this.deviceWatchVersion) {
        this.deviceSubscription = subscription
      } else {
        subscription.cancel()
      }
    } catch (_) {
      if (version === this.deviceWatchVersion) {
        this.watching = false
        this.connectionFailed()
      }
    }
  }

  private connectionFailed(message: string = ''): void {
    this.deviceStatus = 'unavailable'
    this.deviceReconnecting = false
    this.deviceDetail = message
  }

  private foregroundChanged(): void {
    if (this.foreground && this.presented) {
      this.watchDevice()
    } else {
      this.stopWatchingDevice()
    }
  }

  private stopWatchingDevice(): void {
    this.deviceWatchVersion += 1
    this.deviceSubscription?.cancel()
    this.deviceSubscription = undefined
    this.watching = false
    this.deviceStatus = 'checking'
    this.deviceReconnecting = false
  }

  aboutToDisappear(): void {
    this.stopWatchingDevice()
  }

  private handleBack(): void {
    if (this.sessionPickerOpen) {
      this.sessionPickerOpen = false
    } else {
      this.handleClose()
    }
  }

  private saveDraft(): void {
    if (!this.text.trim() && this.attachments.length === 0 && !this.loadedDraft) return
    if (!this.draftStore) throw new Error('草稿目录无效')
    const previous = this.loadedDraft
    if (previous && previous.text === this.text && (previous.targetSessionId ?? '') === this.targetSessionId &&
      (previous.createdSessionId ?? '') === this.createdSessionId &&
      previous.attachments.length === this.attachments.length &&
      previous.attachments.every((item: DraftAttachment, index: number): boolean =>
        item.uri === this.attachments[index].uri)) return
    const id = this.ensureDraftId()
    const record: DraftRecord = {
      id: id,
      text: this.text,
      attachments: this.attachments.map(draftAttachment),
      createdAt: this.loadedDraft && this.loadedDraft.id === id ? this.loadedDraft.createdAt : Date.now(),
      updatedAt: Date.now()
    }
    if (this.targetSessionId) {
      record.targetSessionId = this.targetSessionId
    }
    if (this.createdSessionId) {
      record.createdSessionId = this.createdSessionId
    }
    this.draftStore.save(record)
    if (this.historyIndex >= 0) {
      this.drafts = this.drafts.map((draft: DraftRecord): DraftRecord => draft.id === id ? record : draft)
    }
    this.loadedDraft = record
    if (this.unsavedDraftId === id) this.unsavedDraftId = ''
    this.notifyDraftsChanged()
  }

  private async sendMessage(): Promise<void> {
    if (!this.canSend()) return
    this.error = ''
    try {
      if (this.targetSessionId === '__new__') {
        if (this.createdSessionId) {
          await this.sendToNewSession(this.createdSessionId)
        } else {
          this.saveDraft()
          if (!this.onCreateSession(this.endpointId, (id: string): Promise<void> => this.sendToNewSession(id))) {
            this.error = '电脑未连接，无法创建会话'
          }
        }
      } else {
        await this.deliverDraft(this.targetSessionId)
        this.onClose(this.returnText || this.clearSourceText ? '' : undefined)
      }
    } catch (error) {
      this.error = error instanceof Error ? error.message : '发送失败，请重试'
    }
  }

  private async sendToNewSession(sessionId: string): Promise<void> {
    this.createdSessionId = sessionId
    const index = this.historyIndex
    await this.deliverDraft(sessionId)
    this.clearSourceText = this.clearSourceText || this.returnText
    if (this.drafts.length > 0) {
      this.openDraft(this.drafts[Math.min(Math.max(index, 0), this.drafts.length - 1)])
    } else {
      this.loadedDraft = undefined
      this.editId = ''
      this.historyIndex = -1
      this.text = ''
      this.attachments = []
      this.returnText = false
      this.createdSessionId = ''
      this.targetSessionId = sessionId
      this.updateTargetTitle()
      this.importNotice = ''
    }
    this.onSentToNewSession(sessionId)
  }

  private async deliverDraft(sessionId: string): Promise<void> {
    const host = this.host
    const endpointId = this.endpointId
    if (!host || !endpointId || host.selectedEndpointId() !== endpointId) throw new Error('电脑已切换，请重新打开草稿')
    this.sending = true
    try {
      this.saveDraft()
      const shell = await host.openAgentShell()
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext
      const files = this.attachments.map((item: AttachmentItem): DraftUploadFile => ({
        name: item.name,
        path: item.uri.startsWith('/') ? item.uri : new fileUri.FileUri(item.uri).path
      }))
      await shell.sendDraft(context.cacheDir, endpointId, sessionId, this.text, files)
      try {
        await this.removeCurrentDraft()
      } catch (_) {
        // 发送已经成功，保留其他草稿，并避免把当前状态当成发送失败。
        this.drafts = this.drafts.filter(draft => draft.id !== this.editId)
        try { this.getUIContext().getPromptAction().showToast({ message: '已发送，草稿清理失败' }) }
        catch (_) { console.error('无法显示草稿清理结果') }
      }
    } finally {
      this.sending = false
    }
  }

  private async removeCurrentDraft(): Promise<void> {
    if (!this.draftStore) return
    if (this.editId) {
      this.drafts = await this.draftStore.remove(this.editId)
      this.notifyDraftsChanged()
    } else {
      this.drafts = this.draftStore.load()
    }
  }

  private async handleClose(): Promise<void> {
    if (this.busy()) return
    this.closing = true
    this.error = ''
    try {
      if (this.returnText && this.attachments.length === 0) {
        if (this.editId) await this.removeCurrentDraft()
        this.onClose(this.text)
      } else {
        this.saveDraft()
        this.onClose(this.returnText || this.clearSourceText ? '' : undefined)
      }
    } catch (_) {
      this.error = '保存草稿失败，请重试'
    } finally {
      this.closing = false
    }
  }

  private switchHistory(index: number): void {
    if (this.busy()) return
    const draft = this.drafts[index]
    if (!draft || index === this.historyIndex) return
    try {
      this.saveDraft()
      if (this.returnText) this.clearSourceText = true
      this.openDraft(draft)
    } catch (_) {
      this.error = '保存草稿失败，请重试'
      this.historySwiper.changeIndex(this.historyIndex, false)
    }
  }

  private async deleteDraft(): Promise<void> {
    if (this.busy()) return
    this.closing = true
    this.error = ''
    const currentIndex = this.drafts.findIndex((draft: DraftRecord): boolean => draft.id === this.editId)
    try {
      await this.removeCurrentDraft()
      if (this.drafts.length > 0) {
        this.openDraft(this.drafts[Math.min(Math.max(0, currentIndex), this.drafts.length - 1)])
      } else {
        this.onClose(this.clearSourceText ? '' : undefined)
      }
    } catch (_) {
      this.error = '删除草稿失败，请重试'
    } finally {
      this.closing = false
    }
  }

  private selectSession(session: SessionOption): void {
    this.targetSessionId = session.id
    this.targetSessionTitle = session.title
    this.sessionPickerOpen = false
    this.createdSessionId = ''
  }

  private newSession(): void {
    if (this.targetSessionId !== '__new__') this.createdSessionId = ''
    this.targetSessionId = '__new__'
    this.targetSessionTitle = '新建会话'
    this.sessionPickerOpen = false
    if (this.canSend()) void this.sendMessage()
  }

  private busy(): boolean {
    return this.loading || this.picking || this.importing || this.sending || this.closing
  }

  private canSend(draft?: DraftRecord): boolean {
    const isOtherDraft = draft && draft.id !== this.editId
    const text = isOtherDraft ? draft.text : this.text
    const attachments = isOtherDraft ? draft.attachments : this.attachments
    return this.deviceStatus === 'online' && !this.busy() && this.targetSessionId.length > 0 &&
      (text.trim().length > 0 || attachments.length > 0)
  }

  private removeAttachment(uri: string): void {
    this.attachments = this.attachments.filter((item: AttachmentItem): boolean => item.uri !== uri)
  }

  private async pickImages(): Promise<void> {
    if (this.busy()) return
    this.picking = true
    try {
      const photoPicker = new photoAccessHelper.PhotoViewPicker()
      const result = await photoPicker.select({
        MIMEType: photoAccessHelper.PhotoViewMIMETypes.IMAGE_TYPE,
        maxSelectNumber: MAX_PICK_COUNT
      })
      await this.importAttachments(result.photoUris, true)
    } catch (_) {
      // 取消选择或读取失败，保留已有附件。
    } finally {
      this.picking = false
    }
  }

  private async pickFiles(): Promise<void> {
    if (this.busy()) return
    this.picking = true
    try {
      const documentPicker = new picker.DocumentViewPicker()
      const uris = await documentPicker.select({ maxSelectNumber: MAX_PICK_COUNT })
      await this.importAttachments(uris)
    } catch (_) {
      // 取消选择或读取失败，保留已有附件。
    } finally {
      this.picking = false
    }
  }

  private async importAttachments(uris: string[], fromPhotos: boolean = false, imageUris: string[] = []): Promise<void> {
    if (!uris.length) return
    this.importing = true
    this.error = ''
    this.importNotice = ''
    let compressed = 0
    try {
      for (const uri of uris) {
        try {
          if (await this.importAttachment(uri, fromPhotos || imageUris.includes(uri))) compressed += 1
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
    this.editId = this.draftStore.create(this.text, []).id
    return this.editId
  }

  private async importAttachment(uri: string, fromPhotos: boolean): Promise<boolean> {
    if (!this.draftStore) throw new Error('草稿目录无效')
    const id = this.ensureDraftId()
    const original = fileName(uri)
    let name = original.length > 0 ? original : 'attachment'
    const mime = imageMimeType(name)
    let type = fromPhotos || mime !== 'image/*' ? mime : 'application/octet-stream'
    let compressed = false
    const storeDirectory = this.draftStore.prepareAttachmentDirectory(id)
    const target = storeDirectory + '/' + util.generateRandomUUID()
    let source: fileIo.File | undefined
    try {
      source = fileIo.openSync(uri, fileIo.OpenMode.READ_ONLY)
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
      throw new Error((error as Error).message || '无法添加附件')
    } finally {
      if (source) {
        try {
          fileIo.closeSync(source)
        } catch (_) {
          console.warn('无法关闭草稿附件文件')
        }
      }
    }
    const item: AttachmentItem = { name: name, uri: target, type: type }
    const next = this.attachments.slice()
    next.push(item)
    this.attachments = next
    return compressed
  }

  build() {
    Stack() {
      if (this.historyIndex >= 0) {
        Swiper(this.historySwiper) {
          ForEach(this.drafts, (draft: DraftRecord, index: number) => {
            this.editorPage(draft, index)
          }, (draft: DraftRecord): string => draft.id)
        }
        .width('100%').height('100%').index(this.historyIndex).loop(false).indicator(false)
        .cachedCount(1).disableSwipe(this.busy() || this.sessionPickerOpen)
        .accessibilityDescription('左右滑动切换草稿')
        .onChange((index: number) => { this.switchHistory(index) })
        .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT], [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM])
      } else {
        this.editorPage()
      }

      if (this.sessionPickerOpen) {
        this.sessionPickerSheet()
      }
    }
    .width('100%').height('100%')
  }

  @Builder
  private editorPage(draft?: DraftRecord, index: number = -1) {
    Column() {
      this.navBar(index)
      Divider().color(BORDER).strokeWidth(0.5)
      this.editorArea(draft)
      this.attachmentArea(draft)
      Blank()
      this.bottomBar(draft)
    }
    .width('100%').height('100%').backgroundColor(PAGE_BACKGROUND)
    .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT], [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM])
  }

  @Builder
  private navBar(index: number) {
    Row() {
      Button({ type: ButtonType.Normal }) {
        SymbolGlyph($r('sys.symbol.chevron_left')).fontSize(18).fontColor([ACCENT])
      }
      .width(TOUCH_SIZE).height(TOUCH_SIZE).padding(0).borderRadius(PANEL_RADIUS)
      .backgroundColor(Color.Transparent).accessibilityText('返回')
      .enabled(!this.busy())
      .onClick(() => { this.handleClose() })

      ComputerConnection({ status: this.deviceStatus, reconnecting: this.deviceReconnecting, detail: this.deviceDetail,
        interactive: this.foreground && (index < 0 || this.historyIndex === index) && !this.sessionPickerOpen,
        onReconnect: () => {
          this.host?.reconnect(this.activeEndpointId).catch((error: Error) => { this.error = error.message })
        } })

      Text(index >= 0 && this.drafts.length > 1 ? `草稿  ${index + 1} / ${this.drafts.length}` : '草稿')
        .fontSize(TITLE_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
        .layoutWeight(1).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })

      Button({ type: ButtonType.Normal }) {
        SymbolGlyph($r('sys.symbol.trash')).fontSize(18).fontColor([ERROR_TEXT])
      }
      .width(TOUCH_SIZE).height(TOUCH_SIZE).padding(0).backgroundColor(Color.Transparent)
      .accessibilityText('删除草稿')
      .enabled(!this.busy() && (index >= 0 || !!this.editId || !!this.text || this.attachments.length > 0))
      .onClick(() => { this.deleteDraft() })
    }
    .width('100%').padding({ left: 4, right: PAGE_INSET, top: 4, bottom: 4 })
    .constraintSize({ minHeight: 52 })
  }

  @Builder
  private editorArea(draft?: DraftRecord) {
    Column() {
      TextArea({ text: draft && draft.id !== this.editId ? draft.text : this.text, placeholder: '输入任务规划...' })
        .fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).placeholderColor(SECONDARY_TEXT)
        .backgroundColor(SURFACE).borderRadius(PANEL_RADIUS)
        .border({ width: 0.5, color: BORDER })
        .padding(PAGE_INSET).constraintSize({ minHeight: 88, maxHeight: 280 })
        .enabled(!this.busy())
        .onChange((value: string) => {
          if (!draft || draft.id === this.editId) this.text = value
        })
    }
    .width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET, top: PAGE_INSET })
  }

  private draftAttachments(draft?: DraftRecord): AttachmentItem[] {
    return draft && draft.id !== this.editId ? draft.attachments : this.attachments
  }

  @Builder
  private attachmentArea(draft?: DraftRecord) {
    Column({ space: CONTENT_GAP }) {
      Scroll() {
        Row({ space: 10 }) {
          ForEach(this.draftAttachments(draft).filter((item: AttachmentItem): boolean => isImageType(item.type)),
            (item: AttachmentItem) => {
              Stack({ alignContent: Alignment.TopEnd }) {
                Image(item.uri.startsWith('/') ? fileUri.getUriFromPath(item.uri) : item.uri)
                  .width(IMAGE_TILE_SIZE).height(IMAGE_TILE_SIZE).borderRadius(IMAGE_TILE_RADIUS)
                  .objectFit(ImageFit.Cover)
                  .border({ width: 0.5, color: BORDER })
                  .accessibilityText(item.name)
                Button({ type: ButtonType.Normal }) {
                  SymbolGlyph($r('sys.symbol.xmark')).fontSize(10).fontColor([PRIMARY_TEXT])
                }
                .width(20).height(20).borderRadius(10).padding(0).margin({ top: 2, right: 2 })
                .backgroundColor(BORDER)
                .accessibilityText('移除图片')
                .enabled(!this.busy())
                .onClick(() => { this.removeAttachment(item.uri) })
              }
            }, (item: AttachmentItem): string => item.uri)
          Button({ type: ButtonType.Normal }) {
            SymbolGlyph($r('sys.symbol.plus')).fontSize(24).fontColor([ACCENT])
          }
          .width(IMAGE_TILE_SIZE).height(IMAGE_TILE_SIZE).padding(0)
          .backgroundColor(SURFACE).border({ width: 0.5, color: BORDER, radius: IMAGE_TILE_RADIUS })
          .accessibilityText('添加图片')
          .enabled(!this.busy())
          .onClick(() => { this.pickImages() })
        }
        .padding({ left: PAGE_INSET, right: PAGE_INSET })
      }
      .width('100%').align(Alignment.Start)
      .scrollable(ScrollDirection.Horizontal).scrollBar(BarState.Off)

      Scroll() {
        Row({ space: 10 }) {
          Button({ type: ButtonType.Normal }) {
            Row({ space: 6 }) {
              SymbolGlyph($r('sys.symbol.paperclip')).fontSize(14).fontColor([ACCENT])
              Text('添加附件').fontSize(META_SIZE).fontColor(ACCENT)
            }
          }
          .padding({ left: 12, right: 12, top: 7, bottom: 7 })
          .backgroundColor(SURFACE).border({ width: 0.5, color: BORDER, radius: 8 })
          .enabled(!this.busy())
          .onClick(() => { this.pickFiles() })

          ForEach(this.draftAttachments(draft).filter((item: AttachmentItem): boolean => !isImageType(item.type)),
            (item: AttachmentItem) => {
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
                .accessibilityText('移除附件')
                .enabled(!this.busy())
                .onClick(() => { this.removeAttachment(item.uri) })
              }
              .padding({ left: 10, right: 6, top: 8, bottom: 8 }).borderRadius(8)
              .backgroundColor(SURFACE).border({ width: 0.5, color: BORDER })
              .constraintSize({ maxWidth: 180 })
            }, (item: AttachmentItem): string => item.uri)
        }
        .padding({ left: PAGE_INSET, right: PAGE_INSET })
      }
      .width('100%').align(Alignment.Start)
      .scrollable(ScrollDirection.Horizontal).scrollBar(BarState.Off)
    }
    .width('100%').padding({ top: CONTENT_GAP })
  }

  @Builder
  private bottomBar(draft?: DraftRecord) {
    Column() {
      if ((!draft || draft.id === this.editId) && this.importNotice) {
        Text(this.importNotice).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
      }
      if ((!draft || draft.id === this.editId) && this.error) {
        Text(this.error).fontSize(META_SIZE).fontColor(ERROR_TEXT)
      }
      Row({ space: 8 }) {
        Button({ type: ButtonType.Normal }) {
          Row({ space: 6 }) {
            Text(this.targetSessionTitle || '选择会话').fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
              .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).layoutWeight(1)
            SymbolGlyph($r('sys.symbol.chevron_up')).fontSize(12).fontColor([SECONDARY_TEXT])
          }
          .width('100%')
        }
        .height(COMPOSER_HEIGHT).layoutWeight(1).borderRadius(COMPOSER_RADIUS)
        .padding({ left: 12, right: 12 }).backgroundColor(SURFACE)
        .enabled(!this.busy())
        .accessibilityText(this.targetSessionTitle ? '发送到，' + this.targetSessionTitle : '选择会话')
        .onClick(() => { this.sessionPickerOpen = true })

        Button(this.sending ? '发送中' : '发送', { type: ButtonType.Normal }).height(COMPOSER_HEIGHT)
          .fontSize(BODY_SIZE).fontColor(ACCENT_TEXT).backgroundColor(ACCENT)
          .borderRadius(COMPOSER_RADIUS).padding({ left: 18, right: 18 })
          .enabled(this.canSend(draft))
          .onClick(() => { this.sendMessage() })
      }
      .width('100%')
    }
    .width('100%').padding({ left: PAGE_INSET, right: PAGE_INSET, top: CONTENT_GAP, bottom: PAGE_INSET })
  }

  @Builder
  private sessionPickerSheet() {
    Stack({ alignContent: Alignment.Bottom }) {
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
          .constraintSize({ maxHeight: '45%' }).scrollBar(BarState.Auto)
        }
      }
      .width('100%').backgroundColor(SURFACE)
      .borderRadius({ topLeft: 16, topRight: 16 })
    }
    .width('100%').height('100%')
  }
}
