import { common } from '@kit.AbilityKit'
import { fileIo, fileUri } from '@kit.CoreFileKit'
import { image } from '@kit.ImageKit'
import { Download, Dy as NativeDy, DyPlayback, DySearchPage, DyVideo, ResponsError } from 'liblokiworkspace.so'
import { DyLocalVideo, DyStorage, dyStorage } from './DyStorage'
import { ACCENT, ACCENT_TEXT, DyPage, BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PAGE_INSET,
  PAGE_MAX_WIDTH, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT, SURFACE, TOUCH_SIZE,
  setSystemColors } from './DyPage'
import { DyPlayer, exportDyVideo } from './DyPlayer'
import { DyLibraryScreen } from './DyLibraryScreen'
import { DyDownloads, DyDownloadTask, dyDownloads } from './DyDownloads'
import { DyDownloadsScreen } from './DyDownloadsScreen'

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

const SEARCH_PAGE_WIDTH: number = PAGE_MAX_WIDTH
const SEARCH_PAGE_SIZE: number = 15

function formatDuration(seconds: number | null): string {
  if (seconds === null) return ''
  const minutes = Math.floor(seconds / 60)
  const remaining = Math.floor(seconds % 60)
  return minutes + ':' + (remaining < 10 ? '0' : '') + remaining
}

@Component
export struct DyScreen {
  @Prop @Watch('visibilityChanged') visible: boolean = false
  @Link @Watch('playingChanged') playing: string
  @Link downloading: boolean
  connect: () => Promise<DyConnection> = async () => { throw new Error('手机助理尚未初始化') }
  @State private keyword: string = ''
  @State private rows: ResultRow[] = []
  @State private tasks: DyDownloadTask[] = []
  @State private queueError: string = ''
  @State private page: number = 0
  @State private nextPage: number = 0
  @State private searching: boolean = false
  @State private searchError: string = ''
  @State private actionError: string = ''
  @State private online: boolean = false
  @State private slide: number = 0
  @State private openingPlayback: boolean = false
  @State private playingTitle: string = ''
  @State private localVideos: DyLocalVideo[] = []
  @State private endpoint: string = ''
  private submitted: string = ''
  private searchRevision: number = 0
  private playbackRevision: number = 0
  private pageRevision: number = 0
  private observer?: DySubscription
  private module?: NativeDy
  private downloads?: DyDownloads
  private storage?: DyStorage
  private stopWatchingStorage?: () => void
  private stopWatchingDownloads?: () => void
  private playback?: DyPlayback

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
    try {
      this.downloads = dyDownloads(context, this.storage)
      this.stopWatchingDownloads ??= this.downloads.observe(state => {
        this.tasks = state.tasks
        this.queueError = state.storageError
      })
    } catch (_) {
      this.queueError = '无法打开下载记录'
    }
    this.storage.collect()
    this.refreshLocalVideos()
    if (!this.observer) this.watch(++this.pageRevision)
  }

  private hide(): void {
    this.pageRevision++
    this.observer?.cancel()
    this.observer = undefined
    this.stopWatchingStorage?.()
    this.stopWatchingStorage = undefined
    this.stopWatchingDownloads?.()
    this.stopWatchingDownloads = undefined
    this.downloads?.disconnect()
  }

  aboutToDisappear(): void {
    this.hide()
    this.playing = ''
    this.resetTarget()
  }

  private async watch(revision: number): Promise<void> {
    try {
      const connection = await this.connect()
      if (revision !== this.pageRevision) return
      this.module = connection.module
      const observer = await connection.watch((state: DyConnectionState) => {
        if (revision !== this.pageRevision) return
        const endpoint = state.endpointId
        if (this.endpoint !== endpoint) this.resetTarget()
        this.endpoint = endpoint
        this.online = state.online
        if (state.online && endpoint) this.downloads?.connect(endpoint, connection.module, connection.downloader)
        else this.downloads?.disconnect(endpoint)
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
    this.playbackRevision++
    this.openingPlayback = false
    if (this.playback) this.playing = ''
    this.searching = false
    this.rows = []
    this.page = 0
    this.nextPage = 0
    this.submitted = ''
    this.searchError = ''
    this.actionError = ''
  }

  private runSearch(page: number = 1): void {
    const q = page === 1 ? this.keyword.trim() : this.submitted
    if (!q || this.searching) return
    const module = this.module
    const revision = ++this.searchRevision
    this.searchError = ''
    if (!module || !this.online) {
      this.searchFromCache(q, page, revision)
      return
    }
    const endpoint = this.endpoint
    this.searching = true
    module.search(endpoint, q, page, (result: DySearchPage) => {
      if (revision !== this.searchRevision) return
      this.storage?.cacheSearchResults(result.items)
      this.showResults(q, result.page, result.next_page ?? 0, result.items, revision, module, endpoint)
    }, (error: ResponsError) => {
      if (revision !== this.searchRevision) return
      this.searching = false
      this.searchError = error.message
    })
  }

  private searchFromCache(keyword: string, page: number, revision: number): void {
    try {
      const items = this.storage?.searchCache(keyword) ?? []
      const end = page * SEARCH_PAGE_SIZE
      this.showResults(keyword, page, items.length > end ? page + 1 : 0,
        items.slice(end - SEARCH_PAGE_SIZE, end), revision)
    } catch (_) {
      this.searchError = '无法读取搜索缓存'
    }
  }

  private showResults(keyword: string, page: number, nextPage: number, videos: DyVideo[], revision: number,
    module?: NativeDy, endpoint: string = ''): void {
    this.searching = false
    if (!videos.length && page > 1) {
      this.nextPage = 0
      return
    }
    this.submitted = keyword
    this.page = page
    this.nextPage = nextPage
    const rows: ResultRow[] = videos.map((video: DyVideo): ResultRow => ({ video }))
    this.rows = rows
    for (let lane = 0; lane < 3; lane++) {
      this.fetchCovers(revision, rows, lane, module, endpoint)
    }
  }

  private async readCachedCover(id: string): Promise<image.PixelMap | undefined> {
    try {
      const path = this.storage?.previewThumbnail(id)
      if (!path) return undefined
      const file = fileIo.openSync(path, fileIo.OpenMode.READ_ONLY)
      try {
        const source = image.createImageSource(file.fd)
        try {
          return await source.createPixelMap()
        } finally {
          await source.release()
        }
      } finally {
        fileIo.closeSync(file)
      }
    } catch (_) {
      return undefined
    }
  }

  private async fetchCovers(revision: number, rows: ResultRow[], lane: number,
    module?: NativeDy, endpoint: string = ''): Promise<void> {
    for (let index = lane; index < rows.length && revision === this.searchRevision; index += 3) {
      const id = rows[index].video.id
      try {
        let cover = await this.readCachedCover(id)
        if (!cover && module && revision === this.searchRevision) {
          const bytes = await new Promise<Uint8Array>((resolve, reject) => {
            module.thumbnail(endpoint, id, resolve, reject)
          })
          const buffer = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
          const source = image.createImageSource(buffer)
          try {
            cover = await source.createPixelMap()
          } finally {
            await source.release()
          }
          try {
            this.storage?.cacheThumbnail(id, buffer)
          } catch (_) {
            // 封面仍可用于当前搜索结果。
          }
        }
        if (!cover) continue
        if (revision === this.searchRevision) {
          const current = this.rows.slice()
          current[index] = { video: rows[index].video, cover }
          this.rows = current
        } else {
          await cover.release()
        }
      } catch (_) {
        // 单张封面失败时保留该条结果的占位图。
      }
    }
  }

  private downloadTask(id: string): DyDownloadTask | undefined {
    return this.tasks.find(task => task.video.id === id)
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
    this.playingTitle = entry.video.title
    this.playing = entry.path
  }

  private playingChanged(): void {
    if (this.playing) return
    this.playback?.close()
    this.playback = undefined
  }

  private async playRemote(video: DyVideo): Promise<void> {
    const module = this.module
    if (!module || !this.online || this.openingPlayback) return
    const revision = ++this.playbackRevision
    this.openingPlayback = true
    this.actionError = ''
    try {
      const playback = await module.openPlayback(this.endpoint, video.id)
      if (revision !== this.playbackRevision) {
        playback.close()
        return
      }
      this.playback = playback
      this.playingTitle = video.title
      this.playing = playback.url()
    } catch (error) {
      if (revision === this.playbackRevision) this.actionError = (error as Error).message || '无法打开在线视频'
    } finally {
      if (revision === this.playbackRevision) this.openingPlayback = false
    }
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
  private saveButton(row: ResultRow, task: DyDownloadTask | undefined) {
    if (task && task.status !== 'completed') {
      Button(task.status === 'queued' ? '已排队' : task.status === 'failed' ? '下载失败' : '下载中',
        { type: ButtonType.Capsule })
        .fontSize(META_SIZE).fontColor(task.status === 'failed' ? ERROR_TEXT : ACCENT)
        .backgroundColor(SURFACE).height(TOUCH_SIZE)
        .onClick(() => { this.downloading = true })
    } else {
      Button('下载', { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
        .backgroundColor(SURFACE).height(TOUCH_SIZE).enabled(this.online && !!this.downloads)
        .onClick(() => { this.downloads?.enqueue(row.video, this.endpoint, row.cover) })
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
        if (!local) this.saveButton(row, this.downloadTask(row.video.id))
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
      } else {
        Button('播放', { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
          .backgroundColor(SURFACE).height(TOUCH_SIZE).width('100%')
          .enabled(this.online && !this.openingPlayback).onClick(() => { this.playRemote(row.video) })
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }

  @Builder
  private onlineResults() {
    Column({ space: CONTENT_GAP }) {
      Row({ space: CONTENT_GAP }) {
        TextInput({ placeholder: '搜索视频', text: this.keyword }).layoutWeight(1)
          .fontColor(PRIMARY_TEXT).placeholderColor(SECONDARY_TEXT).backgroundColor(SURFACE)
          .height(TOUCH_SIZE).enterKeyType(EnterKeyType.Search)
          .onChange((value: string) => { this.keyword = value }).onSubmit(() => { this.runSearch() })
        Button('搜索', { type: ButtonType.Capsule }).height(TOUCH_SIZE).fontSize(BODY_SIZE)
          .backgroundColor(ACCENT).fontColor(ACCENT_TEXT).enabled(!!this.keyword.trim() && !this.searching)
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
            .enabled(!this.searching && this.page > 1)
            .onClick(() => { this.keyword = this.submitted; this.runSearch(this.page - 1) })
          Button('下一页').fontSize(META_SIZE).height(TOUCH_SIZE).backgroundColor(SURFACE).fontColor(ACCENT)
            .enabled(!this.searching && this.nextPage > 0)
            .onClick(() => { this.runSearch(this.nextPage) })
        }.width('100%').border({ width: { top: 0.5 }, color: BORDER })
      } else {
        Column({ space: CONTENT_GAP }) {
          if (this.searching) {
            LoadingProgress().width(28).height(28).color(ACCENT)
            Text('正在搜索…').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
          } else if (this.page > 0) {
            Text(this.online ? '未找到相关视频' : '未找到相关的缓存视频').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
          } else if (!this.online) {
            Text('离线时可以搜索已缓存的视频').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).textAlign(TextAlign.Center)
          }
        }.layoutWeight(1).width('100%').justifyContent(FlexAlign.Center)
      }
    }.width('100%').layoutWeight(1)
  }

  @Builder
  private screen() {
    Column({ space: CONTENT_GAP }) {
      if (this.downloading) {
        DyDownloadsScreen({ tasks: this.tasks, localVideos: this.localVideos,
          endpoint: this.online ? this.endpoint : '', storageError: this.queueError,
          onRetry: task => { this.downloads?.retry(task) },
          onCancel: id => { this.downloads?.cancel(id) } })
      } else {
        Swiper() {
          Column() {
            this.onlineResults()
          }.width('100%').height('100%').padding({ bottom: 24 })
          Column({ space: CONTENT_GAP }) {
            if (this.actionError) {
              Text(this.actionError).fontSize(META_SIZE).fontColor(ERROR_TEXT).width('100%').maxLines(3)
            }
            DyLibraryScreen({ entries: this.localVideos,
              onPlay: entry => { this.play(entry) }, onKeep: id => { this.keepVideo(id) },
              onExport: entry => { this.exportFile(entry.path, entry.video.id) } })
          }.width('100%').height('100%').padding({ bottom: 24 })
        }.width('100%').layoutWeight(1).index(this.slide).loop(false).vertical(false).cachedCount(1)
          .indicator(new DotIndicator().bottom(2).color(BORDER).selectedColor(ACCENT))
          .onChange((index: number) => { this.slide = index })
      }
    }.width('100%').constraintSize({ maxWidth: SEARCH_PAGE_WIDTH }).layoutWeight(1)
      .padding({ left: PAGE_INSET, right: PAGE_INSET, top: 4, bottom: 4 })
  }

  @Builder
  private moreMenu() {
    Menu() {
      MenuItem({ content: '下载管理' }).onClick(() => { this.downloading = true })
    }
  }

  @Builder
  private actions() {
    if (this.downloading) {
      Button('返回', { type: ButtonType.Capsule }).height(TOUCH_SIZE).fontSize(META_SIZE).fontColor(ACCENT)
        .backgroundColor(Color.Transparent).onClick(() => { this.downloading = false })
    } else if (!this.playing && !this.openingPlayback) {
      Button('⋯', { type: ButtonType.Capsule }).width(TOUCH_SIZE).height(TOUCH_SIZE)
        .fontSize(24).fontColor(ACCENT).backgroundColor(Color.Transparent)
        .accessibilityText('更多').bindMenu(this.moreMenu())
    }
  }

  build() {
    Stack() {
      if (this.playing) {
        DyPlayer({ path: this.playing, title: this.playingTitle,
          onClose: () => { this.playing = '' },
          onError: () => {
            const remote = this.playback !== undefined
            this.playing = ''
            this.refreshLocalVideos()
            this.actionError = remote ? '无法播放在线视频' : '无法播放离线视频'
          } })
      } else {
        DyPage({ title: this.downloading ? '下载管理' : this.slide === 0 ? 'Dy' : '本地视频',
          content: () => { this.screen() }, actions: () => { this.actions() } })
      }
    }.width('100%').height('100%')
  }
}
