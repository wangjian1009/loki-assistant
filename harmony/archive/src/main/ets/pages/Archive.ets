import { util } from '@kit.ArkTS'
import { image } from '@kit.ImageKit'
import { Archive, ArchiveItem, ArchiveLocalItem, ArchiveRecord, ArchiveSnapshot, ArchiveWatch, ResponsError } from 'liblokiworkspace.so'
import { ACCENT, AppPage, BODY_SIZE, BORDER, ComputerConnection, ERROR_TEXT, META_SIZE,
  PAGE_BACKGROUND, PAGE_MAX_WIDTH, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT, SECTION_SIZE, SURFACE } from 'app_ui'
import { ArchiveDevice, ArchiveHost, ArchiveSubscription } from '../ArchiveHost'

const PENDING_SURFACE = '#202636'
const CONFLICT_SURFACE = '#2B232C'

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
  @State private rows: ArchiveRecord[] = []
  @State private loaded: boolean = false
  @State private syncing: boolean = false
  @State private syncError: string = ''
  @State private refreshing: boolean = false
  @State private previewReceived: number = 0
  @State private previewTotal: number = 0
  @State private imageZoom: number = 1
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
  private previewRequest: number = 0
  private catalogWatch?: ArchiveWatch
  private starting: boolean = false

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
    if (this.starting || this.catalogWatch) return
    const session = ++this.session
    const host = this.getUIContext().getSharedLocalStorage()?.get<ArchiveHost>('archiveHost')
    if (!host) {
      this.connection = 'unavailable'
      this.syncError = '无法打开本地归档'
      this.connectionError = this.syncError
      return
    }
    this.host = host
    this.connection = 'checking'
    this.connectionError = ''
    this.starting = true
    try {
      const archive = await host.openArchive()
      if (session !== this.session) return
      this.archive = archive
      this.catalogWatch = archive.watch((snapshot: ArchiveSnapshot) => {
        if (session === this.session) this.updateCatalog(snapshot)
      })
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
    } finally {
      if (session === this.session) this.starting = false
    }
  }

  private stop(): void {
    this.session++
    this.starting = false
    this.catalogWatch?.cancel()
    this.catalogWatch = undefined
    this.subscription?.cancel()
    this.subscription = undefined
    this.refreshing = false
  }

  private deviceChanged(device?: ArchiveDevice): void {
    if (this.device?.endpointId !== device?.endpointId) this.closePreview()
    this.device = device
    this.connection = device?.status ?? 'no_device'
    this.connectionError = ''
  }

  private updateCatalog(snapshot: ArchiveSnapshot): void {
    this.rows = snapshot.items
    this.loaded = snapshot.loaded
    this.syncing = snapshot.syncing
    this.syncError = snapshot.error ?? ''
    if (!snapshot.syncing) this.refreshing = false
  }

  private syncArchives(): void {
    if (!this.archive) return
    this.refreshing = this.connection === 'online'
    this.archive.refresh()
  }

  private async openPreview(item: ArchiveItem): Promise<void> {
    this.closePreview()
    this.previewItem = item
    this.previewOpen = true
    const archive = this.archive
    const endpoint = this.device?.endpointId
    if (item.preview === null || !archive || !endpoint) return
    const request = ++this.previewRequest
    this.previewLoading = true
    try {
      const bytes = await new Promise<Uint8Array>((resolve, reject) => {
        archive.preview(endpoint, item.name, (received: number, total: number | null) => {
          if (request === this.previewRequest && this.previewLoading) {
            this.previewReceived = received
            this.previewTotal = total ?? 0
          }
        }, resolve, (error: ResponsError) => { reject(error) })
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
    this.previewReceived = 0
    this.previewTotal = 0
    this.imageZoom = 1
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
      if (preview === this.previewRequest) this.closePreview()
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
    ComputerConnection({ status: this.connection, detail: this.connectionError || this.device?.detail || '',
      reconnecting: this.connection !== 'unavailable' && (this.device?.reconnecting ?? false),
      interactive: this.foreground, announceErrors: false,
      onReconnect: () => {
        const endpoint = this.device?.endpointId
        if (endpoint) void this.host?.reconnect(endpoint).catch(() => {})
      } })
  }

  @Builder
  private localRow(item: ArchiveLocalItem) {
    Column({ space: 5 }) {
      Text(item.name).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).maxLines(2)
        .textOverflow({ overflow: TextOverflow.Ellipsis }).width('100%')
      Row() {
        if (item.phase === 'conflict') {
          Text('同名冲突 · 已保留在手机').fontSize(META_SIZE).fontColor(ERROR_TEXT)
        } else {
          Text(item.phase === 'uploading' ? '正在上传' : '等待上传').fontSize(META_SIZE).fontColor(ACCENT)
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
      .borderRadius(PANEL_RADIUS).backgroundColor(item.phase === 'conflict' ? CONFLICT_SURFACE : PENDING_SURFACE)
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
  private magnifiableImage(pixels: image.PixelMap) {
    Scroll() {
      Image(pixels).width('100%').height('100%').objectFit(ImageFit.Contain)
    }.width('100%').layoutWeight(1).align(Alignment.Center).clip(true)
      .scrollable(ScrollDirection.FREE).scrollBar(BarState.Off)
      .minZoomScale(1).maxZoomScale(5).zoomScale(this.imageZoom).enableBouncesZoom(false)
      .onDidZoom((scale: number) => { this.imageZoom = scale })
      .gesture(TapGesture({ count: 2 }).onAction(() => { this.imageZoom = this.imageZoom > 1.01 ? 1 : 2 }))
      .accessibilityDescription('双指缩放或双击放大')
  }

  @Builder
  private previewContents() {
    Column() {
      if (this.previewItem) {
        Column({ space: 8 }) {
          Text(this.previewItem.name).fontSize(SECTION_SIZE).fontColor(PRIMARY_TEXT).width('100%')
          Text(archiveKind(this.previewItem.kind) + ' · ' + fileSize(this.previewItem.size))
            .fontSize(META_SIZE).fontColor(SECONDARY_TEXT).width('100%')
        }.width('100%').padding(20)
        if (this.previewImage) {
          this.magnifiableImage(this.previewImage)
        } else {
          Scroll() {
            Column({ space: 10 }) {
              if (this.previewLoading) {
                if (this.previewTotal > 0) {
                  Text('正在下载预览 · ' + Math.min(100, Math.floor(this.previewReceived * 100 / this.previewTotal)) + '%')
                    .fontSize(META_SIZE).fontColor(SECONDARY_TEXT).width('100%')
                  Progress({ value: this.previewReceived, total: this.previewTotal, type: ProgressType.Linear })
                    .width('100%').color(ACCENT).backgroundColor(BORDER)
                } else {
                  LoadingProgress().height(30).width(30).color(ACCENT)
                }
              } else if (this.previewError) {
                Text(this.previewError).fontSize(BODY_SIZE).fontColor(ERROR_TEXT).width('100%')
              } else if (this.previewItem.preview === null) {
                Text('此文件没有快速预览').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).width('100%')
              } else if (this.previewItem.preview === 'text') {
                Text(this.previewText || '空文件').fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT).width('100%')
                  .copyOption(CopyOptions.LocalDevice)
              }
            }.width('100%').padding({ left: 20, right: 20, bottom: 20 })
          }.width('100%').layoutWeight(1).align(Alignment.Top)
        }
      }
      if (this.previewReady) this.previewActions()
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
    Refresh({ refreshing: this.refreshing }) {
      List({ space: 8 }) {
        if (this.feedback) {
          ListItem() { Text(this.feedback).fontSize(META_SIZE).fontColor(SECONDARY_TEXT) }
        }
        ForEach(this.rows, (row: ArchiveRecord) => {
          ListItem() {
            if (row.state === 'pending') {
              this.localRow(row.item as ArchiveLocalItem)
            } else {
              this.remoteRow(row.item as ArchiveItem)
            }
          }
        }, (row: ArchiveRecord) => row.key)
        if (this.syncError || (this.rows.length === 0 && !this.refreshing)) {
          ListItem() {
            if (this.syncing && !this.loaded) {
              LoadingProgress().width(22).height(22).color(ACCENT)
            } else {
              Text(this.syncError || (this.loaded ? '暂无归档项目' :
                this.connection === 'online' ? '下拉同步归档' : '电脑在线后下拉同步'))
                .fontSize(BODY_SIZE).fontColor(this.syncError ? ERROR_TEXT : SECONDARY_TEXT)
            }
          }
        }
      }.width('100%').height('100%').padding(16)
    }.width('100%').constraintSize({ maxWidth: PAGE_MAX_WIDTH }).layoutWeight(1)
      .onRefreshing(() => { void this.syncArchives() })
      .bindSheet($$this.previewOpen, this.previewContents(), { height: SheetSize.LARGE,
        backgroundColor: PAGE_BACKGROUND, onDisappear: () => { this.closePreview() } })
  }

  build() {
    Column() {
      AppPage({ title: '归档', titleLeading: () => { this.connectionStatus() }, content: () => { this.contents() } })
    }.width('100%').height('100%')
  }
}
