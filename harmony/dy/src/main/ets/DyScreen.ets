import { common } from '@kit.AbilityKit'
import { preferences } from '@kit.ArkData'
import { fileUri } from '@kit.CoreFileKit'
import { image } from '@kit.ImageKit'
import { Download, DownloadHandle, DownloadProgress, DownloadedFile, Dy as NativeDy, DyLocalDownloadError,
  DyLocalDownloadHandle, DySearchPage, DyVideo, ResponsError } from 'liblokiworkspace.so'
import { DyLocalVideo, DyPendingVideo, DyStorage, dyStorage } from './DyStorage'
import { ACCENT, ACCENT_TEXT, DyPage, BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PAGE_INSET,
  PAGE_MAX_WIDTH, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT, SURFACE, TOUCH_SIZE,
  setSystemColors } from './DyPage'
import { DyPlayer, exportDyVideo } from './DyPlayer'

export interface DyConnectionState {
  endpointId: string
  online: boolean
}

export interface DySubscription {
  cancel(): void
}

export interface DyConnection {
  module: NativeDy
  downloader: Download
  watch: (changed: (state: DyConnectionState) => void, failed: (message: string) => void) => Promise<DySubscription>
}

interface ResultRow {
  video: DyVideo
  cover?: image.PixelMap
}

interface SaveState {
  id: string
  status: string
  received: number
  total?: number
}

const SEARCH_PAGE_WIDTH: number = PAGE_MAX_WIDTH

function formatDuration(seconds: number | null): string {
  if (seconds === null) return ''
  const minutes = Math.floor(seconds / 60)
  const remaining = Math.floor(seconds % 60)
  return minutes + ':' + (remaining < 10 ? '0' : '') + remaining
}

function formatDownloaded(bytes: number): string {
  return (bytes / 1048576).toFixed(1) + ' MB'
}

function downloadError(error: DyLocalDownloadError): string {
  if (error.kind !== 'file') return error.message
  if (error.reason === 'destination_exists') return '视频已保存到手机'
  if (error.reason === 'open_failed') return '无法在手机上创建视频文件'
  if (error.reason === 'write_failed') return '写入手机失败，请检查可用空间'
  return '无法完成手机文件保存'
}

@Component
export struct DyScreen {
  @Prop @Watch('visibilityChanged') visible: boolean = false
  @Link playing: string
  connect: () => Promise<DyConnection> = async () => { throw new Error('手机助理尚未初始化') }
  onClose: () => void = () => {}
  @State private keyword: string = ''
  @State private rows: ResultRow[] = []
  @State private saves: SaveState[] = []
  @State private page: number = 0
  @State private nextPage: number = 0
  @State private searching: boolean = false
  @State private searchError: string = ''
  @State private actionError: string = ''
  @State private online: boolean = false
  @State private allowLocalDownload: boolean = true
  @State private showingOffline: boolean = false
  @State private localVideos: DyLocalVideo[] = []
  private endpoint: string = ''
  private submitted: string = ''
  private searchRevision: number = 0
  private downloadRevision: number = 0
  private pageRevision: number = 0
  private observer?: DySubscription
  private module?: NativeDy
  private downloader?: Download
  private storage?: DyStorage
  private stopWatchingStorage?: () => void
  private downloadSettings?: preferences.Preferences
  private handles: Map<string, DownloadHandle | DyLocalDownloadHandle> = new Map()

  private visibilityChanged(): void {
    if (this.visible) this.show()
    else this.hide()
  }

  aboutToAppear(): void {
    if (this.visible) this.show()
  }

  private show(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    setSystemColors(context)
    this.storage = dyStorage(context.filesDir)
    this.stopWatchingStorage ??= this.storage.observe(() => { this.refreshLocalVideos() })
    this.storage.collect()
    this.refreshLocalVideos()
    if (!this.downloadSettings) {
      try {
        this.downloadSettings = preferences.getPreferencesSync(context, { name: 'dy_download' })
        this.allowLocalDownload = this.downloadSettings.getSync('allow_local', true) !== false
      } catch (_) {
        this.actionError = '无法读取手机直连开关'
      }
    }
    if (!this.observer) this.watch(++this.pageRevision)
  }

  private setAllowLocalDownload(enabled: boolean): void {
    this.allowLocalDownload = enabled
    try {
      this.downloadSettings?.putSync('allow_local', enabled)
      this.downloadSettings?.flushSync()
    } catch (_) {
      this.actionError = '无法保存手机直连开关'
    }
  }

  private hide(): void {
    this.pageRevision++
    this.observer?.cancel()
    this.observer = undefined
    this.stopWatchingStorage?.()
    this.stopWatchingStorage = undefined
  }

  aboutToDisappear(): void {
    this.hide()
    this.playing = ''
    this.resetTarget()
  }

  private goBack(): void {
    if (this.playing) {
      this.playing = ''
      return
    }
    this.onClose()
  }

  private async openLibrary(): Promise<void> {
    try {
      await this.getUIContext().getRouter().pushUrl({ url: 'pages/DyLibrary' })
    } catch (_) {
      this.actionError = '无法打开已保留的视频'
    }
  }

  private async watch(revision: number): Promise<void> {
    try {
      const connection = await this.connect()
      if (revision !== this.pageRevision) return
      this.module = connection.module
      this.downloader = connection.downloader
      const observer = await connection.watch((state: DyConnectionState) => {
        if (revision !== this.pageRevision) return
        const endpoint = state.endpointId
        if (this.endpoint !== endpoint) this.resetTarget()
        this.endpoint = endpoint
        this.online = state.online
      }, (message: string) => {
        if (revision === this.pageRevision) this.searchError = message
      })
      if (revision === this.pageRevision) this.observer = observer
      else observer.cancel()
    } catch (error) {
      if (revision === this.pageRevision) this.searchError = (error as Error).message
    }
  }

  private resetTarget(): void {
    this.searchRevision++
    this.downloadRevision++
    this.searching = false
    this.rows = []
    this.saves = []
    this.page = 0
    this.nextPage = 0
    this.submitted = ''
    this.searchError = ''
    this.actionError = ''
    this.handles.forEach(handle => handle.cancel())
    this.handles.clear()
  }

  private runSearch(page: number = 1): void {
    const q = page === 1 ? this.keyword.trim() : this.submitted
    const module = this.module
    if (!q || !this.online || !module) return
    const endpoint = this.endpoint
    const revision = ++this.searchRevision
    this.searching = true
    this.searchError = ''
    module.search(endpoint, q, page, (result: DySearchPage) => {
      if (revision !== this.searchRevision) return
      this.searching = false
      if (!result.items.length && page > 1) {
        this.nextPage = 0
        return
      }
      this.submitted = q
      this.page = result.page
      this.nextPage = result.next_page ?? 0
      const rows: ResultRow[] = result.items.map((video: DyVideo): ResultRow => ({ video }))
      this.rows = rows
      for (let lane = 0; lane < 3; lane++) {
        this.fetchCovers(module, endpoint, revision, rows, lane)
      }
    }, (error: ResponsError) => {
      if (revision !== this.searchRevision) return
      this.searching = false
      this.searchError = error.message
    })
  }

  private async fetchCovers(module: NativeDy, endpoint: string, revision: number,
    rows: ResultRow[], lane: number): Promise<void> {
    for (let index = lane; index < rows.length && revision === this.searchRevision; index += 3) {
      const path = rows[index].video.thumbnail_url
      if (!path) continue
      try {
        const bytes = await new Promise<Uint8Array>((resolve, reject) => {
          module.thumbnail(endpoint, path, resolve, reject)
        })
        if (revision !== this.searchRevision) return
        const buffer = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
        const source = image.createImageSource(buffer)
        try {
          const cover = await source.createPixelMap()
          if (revision === this.searchRevision) {
            const current = this.rows.slice()
            current[index] = { video: rows[index].video, cover }
            this.rows = current
          } else {
            await cover.release()
          }
        } finally {
          await source.release()
        }
      } catch (_) {
        // 单张封面失败时保留该条结果的占位图。
      }
    }
  }

  private saveState(id: string): SaveState | undefined {
    return this.saves.find((state: SaveState) => state.id === id)
  }

  private updateSave(state: SaveState): void {
    const updated = this.saves.filter((previous: SaveState) => previous.id !== state.id)
    updated.push(state)
    this.saves = updated
  }

  private download(video: DyVideo): void {
    const module = this.module
    const downloader = this.downloader
    const storage = this.storage
    if (!this.online || !module || !downloader || !storage || !/^\d+$/.test(video.id)) return
    const current = this.saveState(video.id)?.status
    if (current === 'starting' || current === 'loading' || current === 'local' || current === 'finishing') return
    const revision = this.downloadRevision
    const endpoint = this.endpoint
    this.actionError = ''
    try {
      if (storage.find(video.id)) {
        this.refreshLocalVideos()
        return
      }
    } catch (_) {
      this.actionError = '无法读取手机下载目录'
      return
    }
    this.updateSave({ id: video.id, status: 'starting', received: 0 })
    module.startDownload(endpoint, video.download_path ?? '/dy/download', video.id, ticket => {
      if (revision !== this.downloadRevision || this.saveState(video.id)?.status !== 'starting') return
      let stage: DyPendingVideo
      try {
        stage = storage.begin(video.id)
      } catch (_) {
        this.updateSave({ id: video.id, status: 'failed', received: 0 })
        this.actionError = '无法创建手机下载目录'
        return
      }
      this.updateSave({ id: video.id, status: 'loading', received: 0 })
      const handle = downloader.downloadToFile(ticket.download_id, stage.path, (progress: DownloadProgress) => {
        if (revision === this.downloadRevision && this.saveState(video.id)?.status === 'loading') {
          this.updateSave({ id: video.id, status: 'loading', received: progress.received_bytes, total: progress.total_bytes })
        }
      }, (_file: DownloadedFile) => {
        this.saveCompleted(storage, stage, video, revision)
      }, error => {
        const source = ticket.source_url
        if (revision === this.downloadRevision && this.allowLocalDownload && source &&
          error.kind === 'services' && error.code === 'download-source-failed') {
          this.downloadLocally(module, source, storage, stage, video, revision)
          return
        }
        storage.discard(stage)
        this.saveFailed(video.id, revision, error)
      })
      this.handles.set(video.id, handle)
    }, error => {
      this.saveFailed(video.id, revision, error)
    })
  }

  private downloadLocally(module: NativeDy, source: string, storage: DyStorage, stage: DyPendingVideo,
    video: DyVideo, revision: number): void {
    const id = video.id
    this.updateSave({ id, status: 'local', received: 0 })
    try {
      const handle = module.downloadLocally(source, stage.path, video.duration_seconds ?? 0, _file => {
        this.saveCompleted(storage, stage, video, revision)
      }, error => {
        storage.discard(stage)
        this.saveFailed(id, revision, error)
      })
      this.handles.set(id, handle)
    } catch (_) {
      storage.discard(stage)
      this.saveFailed(id, revision, { kind: 'local_media', message: '无法启动手机直连下载' })
    }
  }

  private async saveCompleted(storage: DyStorage, stage: DyPendingVideo, video: DyVideo, revision: number): Promise<void> {
    if (revision === this.downloadRevision) {
      this.handles.delete(video.id)
      this.updateSave({ id: video.id, status: 'finishing', received: 0 })
    }
    try {
      const row = this.rows.find(item => item.video.id === video.id)
      await storage.complete(stage, video, row?.cover)
      if (revision === this.downloadRevision) {
        this.saves = this.saves.filter(state => state.id !== video.id)
        this.refreshLocalVideos()
      }
    } catch (_) {
      this.saveFailed(video.id, revision, { kind: 'local_media', message: '无法保存离线视频' })
    }
  }

  private saveFailed(id: string, revision: number, error: DyLocalDownloadError): void {
    if (revision !== this.downloadRevision) return
    this.handles.delete(id)
    this.updateSave({ id, status: 'failed', received: 0 })
    if (error.kind !== 'cancelled') this.actionError = downloadError(error)
  }

  private refreshLocalVideos(): void {
    try {
      this.localVideos = this.storage?.list() ?? []
    } catch (_) {
      this.actionError = '无法读取离线视频'
    }
  }

  private localVideo(id: string): DyLocalVideo | undefined {
    return this.localVideos.find(item => item.video.id === id)
  }

  private keepVideo(id: string): void {
    this.actionError = ''
    try {
      this.storage?.keep(id)
    } catch (_) {
      this.refreshLocalVideos()
      this.actionError = '无法保留视频，缓存可能已过期'
    }
  }

  private play(entry: DyLocalVideo): void {
    this.actionError = ''
    this.playing = entry.path
  }

  private async exportFile(path: string, id: string): Promise<void> {
    try {
      const context = this.getUIContext().getHostContext()
      if (!context) throw new Error('无法取得应用上下文')
      await exportDyVideo(context, path, id)
    } catch (_) {
      this.actionError = '无法将视频导出到所选位置'
    }
  }

  @Builder
  private saveButton(video: DyVideo, state: SaveState | undefined) {
    if (state?.status === 'loading' || state?.status === 'starting' || state?.status === 'local' ||
      state?.status === 'finishing') {
      Button(state.status === 'local' ? '手机直连' : state.status === 'finishing' ? '保存中' :
        (state.received > 0 ? formatDownloaded(state.received) : '准备中'),
        { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
        .backgroundColor(SURFACE).height(TOUCH_SIZE).enabled(state.status === 'loading' || state.status === 'local')
        .accessibilityDescription('下载中，点击取消')
        .onClick(() => { this.handles.get(video.id)?.cancel() })
    } else {
      Button('下载', { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
        .backgroundColor(SURFACE).height(TOUCH_SIZE).enabled(this.online)
        .onClick(() => { this.download(video) })
    }
  }

  @Builder
  private result(row: ResultRow, local: DyLocalVideo | undefined) {
    Column({ space: 4 }) {
      Stack({ alignContent: Alignment.BottomEnd }) {
        if (row.cover) {
          Image(row.cover).width('100%').height('100%').objectFit(ImageFit.Cover)
        } else if (local?.thumbnailPath) {
          Image(fileUri.getUriFromPath(local.thumbnailPath)).width('100%').height('100%').objectFit(ImageFit.Cover)
        } else {
          Column() {
            SymbolGlyph($r('sys.symbol.picture')).fontSize(24).fontColor([SECONDARY_TEXT])
          }.width('100%').height('100%').justifyContent(FlexAlign.Center)
        }
        if (row.video.duration_seconds !== null) {
          Text(formatDuration(row.video.duration_seconds)).fontSize(META_SIZE).fontColor('#FFFFFF')
            .backgroundColor('#CC17191E').borderRadius(4).padding({ left: 5, right: 5, top: 2, bottom: 2 })
            .margin(5)
        }
      }.width('100%').aspectRatio(1.55).borderRadius(PANEL_RADIUS).clip(true).backgroundColor(SURFACE)
      Text(row.video.title || '未命名视频').fontSize(BODY_SIZE).fontWeight(FontWeight.Medium)
        .fontColor(PRIMARY_TEXT).maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis }).width('100%')
      Row({ space: 4 }) {
        Text(row.video.author || 'ID ' + row.video.id).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).layoutWeight(1)
        if (!local) this.saveButton(row.video, this.saveState(row.video.id))
      }.width('100%')
      if (local) {
        Row({ space: 4 }) {
          Button('播放', { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
            .padding({ left: 6, right: 6 }).backgroundColor(SURFACE).height(TOUCH_SIZE).layoutWeight(1)
            .onClick(() => { this.play(local) })
          if (!local.kept) {
            Button('保留', { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
              .padding({ left: 6, right: 6 }).backgroundColor(SURFACE).height(TOUCH_SIZE).layoutWeight(1)
              .onClick(() => { this.keepVideo(row.video.id) })
          }
          Button('导出', { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
            .padding({ left: 6, right: 6 }).backgroundColor(SURFACE).height(TOUCH_SIZE).layoutWeight(1)
            .onClick(() => { this.exportFile(local.path, row.video.id) })
        }.width('100%')
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }

  @Builder
  private onlineResults() {
    Column({ space: CONTENT_GAP }) {
      Row({ space: CONTENT_GAP }) {
        Toggle({ type: ToggleType.Switch, isOn: this.allowLocalDownload })
          .selectedColor(ACCENT).accessibilityText('服务端下载失败时使用手机网络')
          .onChange((enabled: boolean) => { this.setAllowLocalDownload(enabled) })
        Text('手机直连').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
      }.width('100%')
      Row({ space: CONTENT_GAP }) {
        TextInput({ placeholder: '搜索视频', text: this.keyword }).layoutWeight(1)
          .fontColor(PRIMARY_TEXT).placeholderColor(SECONDARY_TEXT).backgroundColor(SURFACE)
          .height(TOUCH_SIZE).enterKeyType(EnterKeyType.Search)
          .onChange((value: string) => { this.keyword = value }).onSubmit(() => { this.runSearch() })
        Button('搜索', { type: ButtonType.Capsule }).height(TOUCH_SIZE).fontSize(BODY_SIZE)
          .backgroundColor(ACCENT).fontColor(ACCENT_TEXT).enabled(this.online && !!this.keyword.trim())
          .onClick(() => { this.runSearch() })
      }.width('100%')
      if (this.searchError || this.actionError) {
        Text(this.searchError || this.actionError).fontSize(META_SIZE).fontColor(ERROR_TEXT)
          .width('100%').maxLines(3)
      }
      if (this.rows.length > 0) {
        Grid() {
          ForEach(this.rows, (row: ResultRow) => {
            GridItem() {
              this.result(row, this.localVideo(row.video.id))
            }
          }, (row: ResultRow) => row.video.id + (row.cover ? '-cover' : ''))
        }.columnsTemplate('1fr 1fr').columnsGap(12).rowsGap(14).layoutWeight(1).width('100%')
        Row({ space: 4 }) {
          Text('第 ' + this.page + ' 页').layoutWeight(1).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          Button('上一页').fontSize(META_SIZE).height(TOUCH_SIZE).backgroundColor(SURFACE).fontColor(ACCENT)
            .enabled(this.online && !this.searching && this.page > 1)
            .onClick(() => { this.keyword = this.submitted; this.runSearch(this.page - 1) })
          Button('下一页').fontSize(META_SIZE).height(TOUCH_SIZE).backgroundColor(SURFACE).fontColor(ACCENT)
            .enabled(this.online && !this.searching && this.nextPage > 0)
            .onClick(() => { this.runSearch(this.nextPage) })
        }.width('100%').border({ width: { top: 0.5 }, color: BORDER })
      } else {
        Column({ space: CONTENT_GAP }) {
          if (this.searching) {
            LoadingProgress().width(28).height(28).color(ACCENT)
            Text('正在搜索…').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
          } else if (!this.online) {
            Text('请在助理中选择一台已配对且在线的电脑').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
              .textAlign(TextAlign.Center)
          } else if (this.page > 0) {
            Text('未找到相关视频').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
          }
        }.layoutWeight(1).width('100%').justifyContent(FlexAlign.Center)
      }
    }.width('100%').layoutWeight(1)
  }

  @Builder
  private offlineResults() {
    if (this.localVideos.some(entry => !entry.kept)) {
      Grid() {
        ForEach(this.localVideos.filter(entry => !entry.kept), (entry: DyLocalVideo) => {
          GridItem() {
            this.result({ video: entry.video }, entry)
          }
        }, (entry: DyLocalVideo) => entry.video.id + (entry.kept ? '-kept' : '-cached'))
      }.columnsTemplate('1fr 1fr').columnsGap(12).rowsGap(14).layoutWeight(1).width('100%')
    } else {
      Column() {
          Text('暂无缓存视频').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
      }.layoutWeight(1).width('100%').justifyContent(FlexAlign.Center)
    }
  }

  @Builder
  private screen() {
    Column({ space: CONTENT_GAP }) {
      if (this.playing) {
        DyPlayer({ path: this.playing, onClose: () => { this.playing = '' }, onError: () => {
          this.playing = ''
          this.refreshLocalVideos()
          this.actionError = '无法播放离线视频'
        } })
      } else {
        Row({ space: CONTENT_GAP }) {
          Button('搜索').fontSize(META_SIZE).height(TOUCH_SIZE)
            .backgroundColor(this.showingOffline ? SURFACE : ACCENT)
            .fontColor(this.showingOffline ? ACCENT : ACCENT_TEXT)
            .onClick(() => { this.showingOffline = false })
          Button('缓存').fontSize(META_SIZE).height(TOUCH_SIZE)
            .backgroundColor(this.showingOffline ? ACCENT : SURFACE)
            .fontColor(this.showingOffline ? ACCENT_TEXT : ACCENT)
            .onClick(() => { this.refreshLocalVideos(); this.showingOffline = true })
        }.width('100%')
        if (this.showingOffline) {
          if (this.actionError) {
            Text(this.actionError).fontSize(META_SIZE).fontColor(ERROR_TEXT).width('100%').maxLines(3)
          }
          this.offlineResults()
        } else {
          this.onlineResults()
        }
      }
    }.width('100%').constraintSize({ maxWidth: SEARCH_PAGE_WIDTH }).layoutWeight(1)
      .padding({ left: PAGE_INSET, right: PAGE_INSET, top: PAGE_INSET, bottom: 4 })
  }

  @Builder
  private actions() {
    Button('已保留').fontSize(META_SIZE).fontColor(ACCENT).backgroundColor(SURFACE)
      .height(TOUCH_SIZE).onClick(() => { this.openLibrary() })
  }

  build() {
    Stack() {
      DyPage({ title: 'Dy', onBack: () => { this.goBack() },
        content: () => { this.screen() }, actions: () => { this.actions() } })
    }.width('100%').height('100%')
  }
}
