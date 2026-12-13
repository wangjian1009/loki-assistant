import { util } from '@kit.ArkTS'
import { image } from '@kit.ImageKit'
import { Archive, ArchiveItem, ArchiveLocalItem, ArchivePage, ResponsError } from 'liblokiworkspace.so'
import { ACCENT, AppPage, BODY_SIZE, BORDER, ComputerConnection, computerConnectionLabel, ERROR_TEXT, META_SIZE,
  PAGE_BACKGROUND, PAGE_MAX_WIDTH, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT, SECTION_SIZE, SURFACE } from 'app_ui'
import { ArchiveDevice, ArchiveHost, ArchiveSubscription } from '../ArchiveHost'

function archiveKind(kind: string): string {
  switch (kind) {
    case 'text': return '文字'
    case 'image': return '图片'
    case 'video': return '视频'
    case 'audio': return '音频'
    case 'document': return '文档'
    default: return '文件'
  }
}

function fileSize(bytes: number): string {
  if (bytes >= 1024 * 1024) return (bytes / (1024 * 1024)).toFixed(1) + ' MB'
  if (bytes >= 1024) return (bytes / 1024).toFixed(1) + ' KB'
  return bytes + ' B'
}

@Entry({ routeName: 'Archive' })
@Component
struct ArchivePageView {
  @LocalStorageLink('archiveForeground') @Watch('foregroundChanged') private foreground: boolean = true
  @LocalStorageLink('archiveFeedback') private feedback: string = ''
  @State private device: ArchiveDevice | undefined = undefined
  @State private connection: string = 'checking'
  @State private connectionError: string = ''
  @State private local: ArchiveLocalItem[] = []
  @State private localError: string = ''
  @State private remote: ArchiveItem[] = []
  @State private remoteLoaded: boolean = false
  @State private remoteLoading: boolean = false
  @State private remoteError: string = ''
  @State private hasMore: boolean = false
  @State private previewOpen: boolean = false
  @State private previewItem: ArchiveItem | undefined = undefined
  @State private previewLoading: boolean = false
  @State private previewReady: boolean = false
  @State private previewError: string = ''
  @State private previewText: string = ''
  @State private previewImage: image.PixelMap | undefined = undefined
  @State private deleting: boolean = false
  @State private deleteError: string = ''
  private host?: ArchiveHost
  private archive?: Archive
  private subscription?: ArchiveSubscription
  private visible: boolean = false
  private session: number = 0
  private request: number = 0
  private previewRequest: number = 0
  private refreshTimer: number = -1
  private completed: number = 0
  private localRefreshSession: number = -1

  onPageShow(): void {
    this.visible = true
    this.foregroundChanged()
  }

  onPageHide(): void {
    this.visible = false
    this.stop()
  }

  aboutToDisappear(): void {
    this.onPageHide()
    this.closePreview()
  }

  private foregroundChanged(): void {
    if (this.visible && this.foreground) {
      this.start()
    } else {
      this.stop()
    }
  }

  private async start(): Promise<void> {
    if (this.refreshTimer >= 0) return
    const session = ++this.session
    const host = this.getUIContext().getSharedLocalStorage()?.get<ArchiveHost>('archiveHost')
    if (!host) {
      this.connection = 'unavailable'
      this.localError = '无法打开本地归档'
      return
    }
    this.host = host
    this.connection = 'checking'
    this.connectionError = ''
    this.refreshTimer = setInterval(() => { void this.refreshLocal(session) }, 600)
    try {
      const archive = await host.openArchive()
      if (session !== this.session) return
      this.archive = archive
      void this.refreshLocal(session)
      const subscription = await host.watchDevice((device?: ArchiveDevice) => {
        if (session === this.session) this.deviceChanged(device)
      }, (message: string) => {
        if (session === this.session) {
          this.connection = 'unavailable'
          this.connectionError = message
        }
      })
      if (session === this.session) {
        this.subscription = subscription
      } else {
        subscription.cancel()
      }
    } catch (error) {
      if (session === this.session) {
        this.connection = 'unavailable'
        this.connectionError = (error as Error).message
      }
    }
  }

  private stop(): void {
    this.session++
    this.request++
    clearInterval(this.refreshTimer)
    this.refreshTimer = -1
    this.subscription?.cancel()
    this.subscription = undefined
    this.remoteLoading = false
  }

  private deviceChanged(device?: ArchiveDevice): void {
    const changed = this.device?.endpointId !== device?.endpointId
    const previouslyOnline = this.connection === 'online'
    this.device = device
    this.connection = device?.status ?? 'no_device'
    this.connectionError = ''
    if (changed) {
      this.request++
      this.remote = []
      this.hasMore = false
      this.remoteError = ''
      this.remoteLoaded = false
      this.remoteLoading = false
      this.closePreview()
    }
    if (this.connection === 'online' && (changed || !previouslyOnline)) {
      void this.loadRemote()
    }
  }

  private async refreshLocal(session: number): Promise<void> {
    const archive = this.archive
    if (!archive || this.localRefreshSession === session) return
    this.localRefreshSession = session
    try {
      const snapshot = await archive.localSnapshot()
      if (session !== this.session) return
      if (!Array.isArray(snapshot.items) || typeof snapshot.completed !== 'number') {
        this.localError = '读取本地归档失败'
        return
      }
      if (snapshot.completed < this.completed) return
      const uploaded = snapshot.completed > this.completed ||
        this.local.some(item => item.phase !== 'conflict' && !snapshot.items.some(next => next.id === item.id))
      this.completed = snapshot.completed
      if (JSON.stringify(this.local) !== JSON.stringify(snapshot.items)) this.local = snapshot.items
      this.localError = ''
      if (uploaded) void this.loadRemote()
    } catch (_) {
      if (session === this.session) this.localError = '读取本地归档失败'
    } finally {
      if (this.localRefreshSession === session) this.localRefreshSession = -1
    }
  }

  private async loadRemote(append: boolean = false): Promise<void> {
    const archive = this.archive
    const endpoint = this.device?.endpointId
    if (!archive || !endpoint || this.connection !== 'online') return
    const before = append && this.remote.length ? this.remote[this.remote.length - 1].name : null
    const request = ++this.request
    this.remoteLoading = true
    this.remoteError = ''
    try {
      const page = await new Promise<ArchivePage>((resolve, reject) => {
        archive.list(endpoint, before, resolve, (error: ResponsError) => { reject(error) })
      })
      if (request !== this.request || endpoint !== this.device?.endpointId) return
      if (!Array.isArray(page.items)) {
        this.remoteError = '读取电脑归档失败'
        return
      }
      this.remote = append ? this.remote.concat(page.items) : page.items
      this.hasMore = page.has_more
      this.remoteLoaded = true
    } catch (error) {
      if (request === this.request) this.remoteError = (error as ResponsError).message || '读取电脑归档失败'
    } finally {
      if (request === this.request) this.remoteLoading = false
    }
  }

  private async openPreview(item: ArchiveItem): Promise<void> {
    this.closePreview()
    this.previewItem = item
    this.previewOpen = true
    const archive = this.archive
    const endpoint = this.device?.endpointId
    if (item.preview === null || !archive || !endpoint || this.connection !== 'online') return
    const request = ++this.previewRequest
    this.previewLoading = true
    try {
      const bytes = await new Promise<Uint8Array>((resolve, reject) => {
        archive.preview(endpoint, item.name, resolve, (error: ResponsError) => { reject(error) })
      })
      if (request !== this.previewRequest) return
      if (item.preview === 'text') {
        this.previewText = util.TextDecoder.create('utf-8').decodeToString(bytes)
      } else {
        const data = new Uint8Array(bytes.length)
        data.set(bytes)
        const source = image.createImageSource(data.buffer)
        try {
          const pixelMap = await source.createPixelMap()
          if (request === this.previewRequest) this.previewImage = pixelMap
          else await pixelMap.release()
        } finally {
          await source.release()
        }
      }
      if (request === this.previewRequest) this.previewReady = true
    } catch (error) {
      if (request === this.previewRequest) this.previewError = (error as ResponsError).message || '预览暂不可用'
    } finally {
      if (request === this.previewRequest) this.previewLoading = false
    }
  }

  private closePreview(): void {
    this.previewRequest++
    this.previewOpen = false
    this.previewLoading = false
    this.previewReady = false
    this.previewItem = undefined
    this.previewError = ''
    this.deleteError = ''
    this.previewText = ''
    if (this.previewImage) {
      void this.previewImage.release()
      this.previewImage = undefined
    }
  }

  private async confirmDelete(): Promise<void> {
    const archive = this.archive
    const endpoint = this.device?.endpointId
    const item = this.previewItem
    if (this.deleting || !this.previewReady || !archive || !endpoint || !item || this.connection !== 'online') return
    const preview = this.previewRequest
    this.deleting = true
    this.deleteError = ''
    try {
      const choice = await this.getUIContext().getPromptAction().showDialog({
        title: '删除归档？',
        message: '将从电脑永久删除「' + item.name + '」。',
        buttons: [{ text: '取消', color: ACCENT }, { text: '删除', color: '#B3261E' }]
      }).catch(() => undefined)
      if (choice?.index !== 1 || preview !== this.previewRequest || this.connection !== 'online') return

      await new Promise<void>((resolve, reject) => {
        archive.delete(endpoint, item.name, resolve, (error: ResponsError) => { reject(error) })
      })
      if (endpoint !== this.device?.endpointId) return
      this.request++
      this.remoteLoading = false
      this.remote = this.remote.filter(entry => entry.name !== item.name)
      if (preview === this.previewRequest) this.closePreview()
      void this.loadRemote()
    } catch (error) {
      if (preview === this.previewRequest) {
        this.deleteError = (error as ResponsError).message || '删除归档失败'
      }
    } finally {
      this.deleting = false
    }
  }

  @Builder
  private connectionStatus() {
    Row({ space: 4 }) {
      Text(computerConnectionLabel(this.connection, this.device?.reconnecting))
        .fontSize(META_SIZE).fontColor(SECONDARY_TEXT).maxLines(1)
      ComputerConnection({ status: this.connection, detail: this.connectionError || this.device?.detail || '',
        reconnecting: this.device?.reconnecting ?? false, compact: true, announceErrors: false,
        onReconnect: () => {
          const endpoint = this.device?.endpointId
          if (endpoint) void this.host?.reconnect(endpoint).catch(() => {})
        } })
    }
  }

  @Builder
  private localRow(item: ArchiveLocalItem) {
    Column({ space: 8 }) {
      Text(item.name).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).maxLines(2)
        .textOverflow({ overflow: TextOverflow.Ellipsis }).width('100%')
      Row() {
        if (item.phase === 'conflict') {
          Text('同名冲突 · 已保留在手机').fontSize(META_SIZE).fontColor(ERROR_TEXT)
        } else {
          Text(item.phase === 'uploading' ? '正在上传' : '等待上传').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          Blank()
          if (item.phase === 'uploading' || item.progress > 0) {
            Text(item.progress + '%').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          }
        }
      }.width('100%')
      if (item.phase === 'uploading' || item.progress > 0 && item.phase !== 'conflict') {
        Progress({ value: item.progress, total: 100, type: ProgressType.Linear })
          .width('100%').color(ACCENT).backgroundColor(BORDER)
      }
    }.width('100%').alignItems(HorizontalAlign.Start).padding(12)
      .borderRadius(PANEL_RADIUS).backgroundColor(SURFACE)
  }

  @Builder
  private remoteRow(item: ArchiveItem) {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 12 }) {
        Column({ space: 5 }) {
          Text(item.name).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).maxLines(2)
            .textOverflow({ overflow: TextOverflow.Ellipsis }).width('100%')
          Text(archiveKind(item.kind) + ' · ' + fileSize(item.size)).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
        }.alignItems(HorizontalAlign.Start).layoutWeight(1)
        SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(13).fontColor([SECONDARY_TEXT])
      }.width('100%').padding(12)
    }.width('100%').padding(0).borderRadius(PANEL_RADIUS).backgroundColor(SURFACE)
      .onClick(() => { void this.openPreview(item) })
  }

  @Builder
  private previewContents() {
    Column() {
      Scroll() {
        Column({ space: 14 }) {
          if (this.previewItem) {
            Text(this.previewItem.name).fontSize(SECTION_SIZE).fontColor(PRIMARY_TEXT).width('100%')
            Text(archiveKind(this.previewItem.kind) + ' · ' + fileSize(this.previewItem.size))
              .fontSize(META_SIZE).fontColor(SECONDARY_TEXT).width('100%')
            if (this.previewLoading) {
              LoadingProgress().height(30).width(30).color(ACCENT)
            } else if (this.previewImage) {
              Image(this.previewImage).width('100%').objectFit(ImageFit.Contain)
            } else if (this.previewError) {
              Text(this.previewError).fontSize(BODY_SIZE).fontColor(ERROR_TEXT)
            } else if (this.previewItem.preview === null) {
              Text('此文件没有快速预览').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
            } else if (this.connection !== 'online' && !this.previewReady) {
              Text('电脑在线后可查看预览').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
            } else if (this.previewItem.preview === 'text') {
              Text(this.previewText || '空文件').fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).width('100%')
                .copyOption(CopyOptions.LocalDevice)
            }
          }
        }.alignItems(HorizontalAlign.Start).width('100%').padding(20)
      }.width('100%').layoutWeight(1).align(Alignment.Top)
      if (this.previewReady) {
        this.previewActions()
      }
    }.width('100%').height('100%').backgroundColor(PAGE_BACKGROUND)
  }

  @Builder
  private previewActions() {
    Column() {
      Divider().color(BORDER)
      if (this.deleteError) {
        Text(this.deleteError).fontSize(META_SIZE).fontColor(ERROR_TEXT).width('100%')
          .padding({ left: 20, right: 20, top: 12 })
      }
      Row({ space: 8 }) {
        Button('删除', { type: ButtonType.Normal })
          .height(44).layoutWeight(1).borderRadius(PANEL_RADIUS)
          .fontSize(BODY_SIZE).fontColor(ERROR_TEXT).backgroundColor(SURFACE)
          .enabled(this.connection === 'online' && !this.deleting)
          .onClick(() => { void this.confirmDelete() })
      }.width('100%').padding({ left: 20, right: 20, top: 12, bottom: 16 })
    }.width('100%')
  }

  @Builder
  private contents() {
    List({ space: 8 }) {
      if (this.feedback || this.localError) {
        ListItem() {
          Text(this.localError || this.feedback).fontSize(META_SIZE)
            .fontColor(this.localError ? ERROR_TEXT : SECONDARY_TEXT)
        }
      }
      if (this.local.length > 0) {
        ListItem() {
          Text('本地').fontSize(SECTION_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
        }
        ForEach(this.local, (item: ArchiveLocalItem) => {
          ListItem() { this.localRow(item) }
        }, (item: ArchiveLocalItem) => item.id + ':' + item.phase + ':' + item.progress)
        ListItem() {
          Divider().color(BORDER).strokeWidth(1).margin({ top: 8, bottom: 8 })
        }
      }
      ListItem() {
        Row() {
          Text('待操作归档').fontSize(SECTION_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          Blank()
          Button('刷新', { type: ButtonType.Normal }).height(34).padding({ left: 8, right: 8 })
            .fontColor(ACCENT).backgroundColor(Color.Transparent)
            .enabled(this.connection === 'online' && !this.remoteLoading)
            .onClick(() => { void this.loadRemote() })
        }.width('100%')
      }
      ForEach(this.remote, (item: ArchiveItem) => {
        ListItem() { this.remoteRow(item) }
      }, (item: ArchiveItem) => item.name + ':' + item.size + ':' + item.preview)
      if (this.remoteError || this.remote.length === 0 || this.connection !== 'online') {
        ListItem() {
          if (this.remoteLoading) {
            LoadingProgress().width(22).height(22).color(ACCENT)
          } else {
            Text(this.remoteError || (this.connection !== 'online'
              ? '电脑在线后更新归档列表' : this.remoteLoaded ? '暂无归档项目' : '正在读取归档…'))
              .fontSize(BODY_SIZE).fontColor(this.remoteError ? ERROR_TEXT : SECONDARY_TEXT)
          }
        }
      }
      if (this.hasMore && this.connection === 'online') {
        ListItem() {
          Button(this.remoteLoading ? '正在加载…' : '加载更多', { type: ButtonType.Normal })
            .fontColor(ACCENT).backgroundColor(Color.Transparent).width('100%')
            .enabled(!this.remoteLoading).onClick(() => { void this.loadRemote(true) })
        }
      }
    }.width('100%').constraintSize({ maxWidth: PAGE_MAX_WIDTH }).layoutWeight(1).padding(16)
      .bindSheet($$this.previewOpen, this.previewContents(), { height: SheetSize.LARGE,
        backgroundColor: PAGE_BACKGROUND, onDisappear: () => { this.closePreview() } })
  }

  build() {
    Column() {
      AppPage({ title: '归档', actions: () => { this.connectionStatus() }, content: () => { this.contents() } })
    }.width('100%').height('100%')
  }
}
