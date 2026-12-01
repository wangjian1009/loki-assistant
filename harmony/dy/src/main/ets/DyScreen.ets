import { common } from '@kit.AbilityKit'
import { Download, Dy as NativeDy, DyPlayback, DySearchPage, DyVideo, ResponsError } from 'liblokiworkspace.so'
import { DyLocalVideo, DyStorage, dyStorage } from './DyStorage'
import { ACCENT, ACCENT_TEXT, DyPage, BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PAGE_BACKGROUND, PAGE_INSET,
  PAGE_MAX_WIDTH, PRIMARY_TEXT, SECONDARY_TEXT, SURFACE, TOUCH_SIZE,
  setSystemColors } from './DyPage'
import { DyPlayer } from './DyPlayer'
import { DyLibraryScreen, DyVideoRow } from './DyLibraryScreen'
import { DyDownloads, DyDownloadTask, downloadSize, dyDownloads } from './DyDownloads'
import { dyTransferScheduler, PreviewJob } from './DyTransferScheduler'
import { DyCollection, DyCollectionKind, DyCollectionTag, DyCollections, dyCollections, mergeDyVideos } from './DyCollections'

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
  thumbnailPath?: string
  previewLoading?: boolean
}

const SEARCH_PAGE_SIZE: number = 15
const PREFETCH_ROWS: number = 5

@Component
export struct DyScreen {
  @Prop @Watch('visibilityChanged') visible: boolean = false
  @Link @Watch('playingChanged') playing: string
  @Link downloading: boolean
  @Link @Watch('collectionOpenChanged') collectionOpen: boolean
  connect: () => Promise<DyConnection> = async () => { throw new Error('手机助理尚未初始化') }
  @State private keyword: string = ''
  @State private rows: ResultRow[] = []
  @State private tasks: DyDownloadTask[] = []
  @State private queueError: string = ''
  @State private collections: DyCollectionTag[] = []
  @State private collectionError: string = ''
  @State private collectionFavorite: boolean = false
  private collectionId: string = ''
  @State private collectionName: string = ''
  @State private listRevision: number = 0
  @State private initialIndex: number = 0
  @State private nextPage: number = 0
  @State private searching: boolean = false
  @State private searchError: string = ''
  @State private actionError: string = ''
  @State private online: boolean = false
  @State private openingPlayback: boolean = false
  @State private playingTitle: string = ''
  @State private playbackErrors: Map<string, string> = new Map()
  @State private localVideos: DyLocalVideo[] = []
  @State private endpoint: string = ''
  private submitted: string = ''
  private collectionKind: DyCollectionKind = 'keyword'
  private collectionStore?: DyCollections
  private visibleVideoId: string = ''
  private firstVisible: number = 0
  private lastVisible: number = -1
  private coverRequested: Set<string> = new Set()
  private searchRevision: number = 0
  private playbackRevision: number = 0
  private playingVideoId: string = ''
  private pageRevision: number = 0
  private observer?: DySubscription
  private module?: NativeDy
  private downloads?: DyDownloads
  private storage?: DyStorage
  private stopWatchingStorage?: () => void
  private stopWatchingDownloads?: () => void
  private playback?: DyPlayback
  private playbackCacheId?: string
  private releasePlaybackPriority?: () => void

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
    try {
      this.collectionStore ??= dyCollections(context.filesDir)
      this.refreshCollections()
    } catch (_) {
      this.collectionError = '无法读取集合'
    }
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
    this.refreshPreviewQueue()
    if (!this.observer) this.watch(++this.pageRevision)
  }

  private hide(): void {
    this.rememberPosition()
    dyTransferScheduler.replacePreviews([])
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
        if (this.endpoint && this.endpoint !== endpoint) this.resetTarget()
        this.endpoint = endpoint
        this.online = state.online
        if (state.online && endpoint) this.downloads?.connect(endpoint, connection.module, connection.downloader)
        else this.downloads?.disconnect(endpoint)
        if (state.online && this.collectionOpen) {
          this.refreshPreviewQueue()
          this.prefetchNext()
        }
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
    this.playbackRevision++
    this.openingPlayback = false
    this.playbackErrors = new Map()
    if (this.playback) this.playing = ''
    this.collectionOpen = false
  }

  private collectionOpenChanged(): void {
    if (this.collectionOpen) return
    this.rememberPosition()
    this.playbackRevision++
    this.openingPlayback = false
    this.searchRevision++
    dyTransferScheduler.replacePreviews([])
    this.collectionId = ''
    this.collectionFavorite = false
    this.collectionName = ''
    this.rows = []
    this.submitted = ''
    this.visibleVideoId = ''
    this.searching = false
    this.nextPage = 0
    this.searchError = ''
    this.actionError = ''
  }

  private refreshCollections(): void {
    this.collections = this.collectionStore?.tags() ?? []
    this.storage?.setCollectionVideos(this.collectionStore?.videoIds() ?? new Set<string>())
    this.collectionError = this.collectionStore?.hasUnreadableEntries ? '部分集合无法读取' : ''
  }

  private rememberPosition(): void {
    if (!this.visibleVideoId) return
    const index = this.rows.findIndex(row => row.video.id === this.visibleVideoId)
    if (index >= 0) this.initialIndex = index
    if (!this.collectionId) return
    try {
      this.collectionStore?.rememberPosition(this.collectionId, this.visibleVideoId)
    } catch (_) {
      this.collectionError = '无法保存浏览位置'
    }
  }

  private startSearch(): void {
    const query = this.keyword.trim()
    if (!query) return
    this.getUIContext().getFocusController().clearFocus()
    this.openCollection('keyword', query, false)
    this.nextPage = 1
    this.loadPage(1)
  }

  private selectCollection(entry: DyCollectionTag): void {
    this.openCollection(entry.kind, entry.name, true)
    this.prefetchNext()
  }

  private selectAuthor(video: DyVideo): void {
    const name = video.author?.trim()
    if (!name || (this.collectionOpen && this.collectionKind === 'author' && this.collectionName === name)) return
    const store = this.collectionStore
    const local = this.localVideos.map(entry => entry.video)
    const source = mergeDyVideos(this.rows.map(row => row.video), mergeDyVideos(local, [video]))
    const matches = store?.authorVideos(name, source) ?? source.filter(item => item.author?.trim() === name)
    this.openCollection('author', name, true, matches)
    this.rememberItems(this.rows.map(row => row.video))
  }

  private toggleFavorite(): void {
    const store = this.collectionStore
    if (!store || !this.collectionId) {
      this.collectionError = '无法读取集合'
      return
    }
    try {
      this.rememberPosition()
      if (this.collectionFavorite) store.unfavorite(this.collectionId)
      else store.favorite(this.collectionId)
      this.collectionFavorite = store.isFavorite(this.collectionId)
      this.refreshCollections()
    } catch (_) {
      this.collectionError = this.collectionFavorite ? '无法取消收藏' : '无法收藏集合'
    }
  }

  private rememberItems(items: DyVideo[], nextPage?: number): void {
    if (!this.collectionId) return
    try {
      this.collectionStore?.rememberItems(this.collectionId, items, nextPage)
      if (this.collectionFavorite) {
        this.storage?.setCollectionVideos(this.collectionStore?.videoIds() ?? new Set<string>())
      }
    } catch (_) {
      this.collectionError = '无法保存集合内容'
    }
  }

  private openCollection(kind: DyCollectionKind, name: string, resume: boolean, extra: DyVideo[] = []): void {
    this.rememberPosition()
    const store = this.collectionStore
    let entry: DyCollection | undefined
    try {
      entry = store?.open(kind, name)
      this.refreshCollections()
    } catch (_) {
      entry = store?.find(kind, name)
      this.collectionError = '无法保存集合的打开时间'
    }
    this.searchRevision++
    this.listRevision++
    this.coverRequested = new Set()
    this.searching = false
    this.searchError = ''
    this.actionError = ''
    this.collectionId = entry?.id ?? ''
    this.collectionFavorite = store?.isFavorite(this.collectionId) ?? false
    this.collectionKind = kind
    this.collectionName = name
    this.submitted = kind === 'keyword' ? name : ''
    if (this.submitted) this.keyword = this.submitted
    const videos = mergeDyVideos(entry?.items ?? [], extra)
    this.rows = videos.map((video): ResultRow => ({ video }))
    this.visibleVideoId = resume ? entry?.position ?? '' : ''
    this.initialIndex = Math.max(0, videos.findIndex(video => video.id === this.visibleVideoId))
    this.firstVisible = this.initialIndex
    this.lastVisible = this.initialIndex
    this.nextPage = resume ? entry?.next_page ?? (kind === 'keyword' ? 1 : 0) : 0
    this.collectionOpen = true
    this.refreshPreviewQueue()
  }

  private loadPage(page: number): void {
    if (!this.submitted || page <= 0 || this.searching) return
    const query = this.submitted
    const revision = this.searchRevision
    this.searchError = ''
    if (!this.module || !this.online) {
      if (page !== 1) return
      try {
        const videos = this.storage?.searchCache(query) ?? []
        this.acceptResults(videos)
      } catch (_) {
        this.searchError = '无法读取搜索缓存'
      }
      return
    }
    this.searching = true
    this.module.search(this.endpoint, query, page, (result: DySearchPage) => {
      if (revision !== this.searchRevision) return
      this.searching = false
      this.nextPage = result.next_page ?? 0
      this.acceptResults(result.items, this.nextPage)
      this.prefetchNext()
    }, (error: ResponsError) => {
      if (revision !== this.searchRevision) return
      this.searching = false
      this.nextPage = page
      this.searchError = error.message
    })
  }

  private acceptResults(videos: DyVideo[], nextPage?: number): void {
    const previous = new Map<string, ResultRow>()
    this.rows.forEach(row => { previous.set(row.video.id, row) })
    const items = mergeDyVideos(this.rows.map(row => row.video), videos)
    this.rows = items.map((video): ResultRow => {
      const row = previous.get(video.id)
      return { video, thumbnailPath: row?.thumbnailPath, previewLoading: row?.previewLoading }
    })
    this.rememberItems(items, nextPage)
    this.storage?.cacheSearchResults(videos)
    this.refreshPreviewQueue()
  }

  private visibleRows(revision: number, first: number, last: number): void {
    if (revision !== this.listRevision || !this.collectionOpen || first < 0 || !this.rows[first]) return
    this.storage?.retainViewedPreviews(this.rows.slice(first, last + 1).map(row => row.video.id))
    this.visibleVideoId = this.rows[first].video.id
    this.firstVisible = first
    this.lastVisible = last
    this.refreshPreviewQueue()
    this.prefetchNext()
  }

  private prefetchNext(): void {
    if (this.collectionOpen && this.online && this.nextPage > 0 && !this.searchError &&
      this.lastVisible >= this.rows.length - PREFETCH_ROWS) {
      this.loadPage(this.nextPage)
    }
  }

  private previewRows(): ResultRow[] {
    if (!this.visible || !this.collectionOpen || this.playing) return []
    return this.rows.slice(this.firstVisible, this.lastVisible + PREFETCH_ROWS + 1)
  }

  private refreshPreviewQueue(): void {
    const revision = this.searchRevision
    const jobs: PreviewJob[] = []
    for (const row of this.previewRows()) {
      if (row.thumbnailPath || this.coverRequested.has(row.video.id)) continue
      jobs.push({ run: () => this.fetchCover(row.video, revision),
        isCurrent: () => revision === this.searchRevision && !this.coverRequested.has(row.video.id) })
    }
    dyTransferScheduler.replacePreviews(jobs)
  }

  private canRequestPreview(id: string, revision: number): boolean {
    if (revision !== this.searchRevision) return false
    const wanted = this.previewRows().some(row => row.video.id === id)
    if (wanted && !dyTransferScheduler.playbackActive()) return true
    this.coverRequested.delete(id)
    if (wanted) this.refreshPreviewQueue()
    return false
  }

  private async fetchCover(video: DyVideo, revision: number): Promise<void> {
    const id = video.id
    this.coverRequested.add(id)
    let thumbnailPath: string | undefined
    let loading = false
    try {
      thumbnailPath = this.storage?.previewThumbnail(id)
      const module = this.online ? this.module : undefined
      if (!thumbnailPath && module && this.canRequestPreview(id, revision)) {
        this.updateCover(id, undefined, true)
        loading = true
        const bytes = await this.requestPreview(module, this.endpoint, id, revision)
        if (bytes) {
          const buffer = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
          thumbnailPath = this.storage?.cacheThumbnail(video, buffer)
        }
      }
    } catch (_) {
      // 单张封面失败时保留该条结果的占位图。
    } finally {
      if (revision === this.searchRevision) {
        if (!this.online) this.coverRequested.delete(id)
        if (thumbnailPath || loading) this.updateCover(id, thumbnailPath, false)
      }
    }
  }

  private requestPreview(module: NativeDy, endpoint: string, id: string, revision: number,
    retry: boolean = true): Promise<Uint8Array | undefined> {
    return new Promise((resolve) => {
      module.thumbnail(endpoint, id, resolve, (error: ResponsError) => {
        if (!retry || error.kind !== 'services' || error.code !== 'too-many-requests') {
          resolve(undefined)
          return
        }
        setTimeout(() => {
          if (!this.canRequestPreview(id, revision)) {
            resolve(undefined)
            return
          }
          this.requestPreview(module, endpoint, id, revision, false).then(resolve, () => { resolve(undefined) })
        }, 350)
      })
    })
  }

  private updateCover(id: string, thumbnailPath: string | undefined, loading: boolean): void {
    const index = this.rows.findIndex(row => row.video.id === id)
    if (index < 0) return
    const current = this.rows.slice()
    current[index] = { video: current[index].video, thumbnailPath, previewLoading: loading }
    this.rows = current
  }

  private downloadTask(id: string): DyDownloadTask | undefined {
    return this.tasks.find(task => task.video.id === id)
  }

  private refreshLocalVideos(): void {
    try {
      this.localVideos = this.storage?.list() ?? []
      try {
        this.collectionStore?.syncDownloads(this.localVideos.map(entry => entry.video.id))
      } catch (_) {
        this.collectionError = '无法同步集合中的下载记录'
      }
    } catch (_) {
      this.actionError = '无法读取离线视频'
    }
  }

  private localVideo(id: string): DyLocalVideo | undefined {
    return this.localVideos.find(item => item.video.id === id)
  }

  private play(entry: DyLocalVideo): void {
    this.showPlayer(entry.video, entry.path)
  }

  private showPlayer(video: DyVideo, path: string): void {
    this.playingVideoId = video.id
    this.playingTitle = video.title
    this.playing = path
  }

  private setPlaybackError(id: string, message?: string): void {
    if (!id || this.playbackErrors.get(id) === message) return
    const errors = new Map(this.playbackErrors)
    if (message) errors.set(id, message)
    else errors.delete(id)
    this.playbackErrors = errors
  }

  private showPlaybackError(row: DyVideoRow): void {
    if (!row.playbackError) return
    this.getUIContext().showAlertDialog({
      title: '播放失败',
      subtitle: row.video.title || '视频 ' + row.video.id,
      message: row.playbackError,
      confirm: { value: '确定', action: () => {} }
    })
  }

  private playingChanged(): void {
    if (this.playing) {
      this.rememberPosition()
      dyTransferScheduler.replacePreviews([])
      return
    }
    this.playingVideoId = ''
    this.playback?.close()
    this.playback = undefined
    this.releasePlaybackPriority?.()
    this.releasePlaybackPriority = undefined
    if (this.playbackCacheId) {
      this.releasePlaybackCache(this.playbackCacheId)
      this.playbackCacheId = undefined
    }
    this.refreshPreviewQueue()
  }

  private releasePlaybackCache(id: string): void {
    try {
      this.storage?.endPlayback(id)
    } catch (_) {
      // 缓存期限仍可根据目录最后修改时间计算。
    }
  }

  private async playRemote(video: DyVideo): Promise<void> {
    const module = this.module
    if (!module || !this.online) {
      this.setPlaybackError(video.id, '请连接电脑后播放。')
      return
    }
    if (this.openingPlayback) return
    const revision = ++this.playbackRevision
    this.openingPlayback = true
    const releasePriority = dyTransferScheduler.prioritizePlayback()
    let opened = false
    let cacheDirectory: string | undefined
    try {
      cacheDirectory = this.storage?.beginPlayback(video)
    } catch (_) {
      // 磁盘缓存不可用时，仍可在线播放。
    }
    try {
      const playback = await module.openPlayback(this.endpoint, video.id, cacheDirectory)
      if (revision !== this.playbackRevision) {
        playback.close()
        if (cacheDirectory) this.releasePlaybackCache(video.id)
        return
      }
      this.playback = playback
      this.releasePlaybackPriority = releasePriority
      opened = true
      if (cacheDirectory) this.playbackCacheId = video.id
      this.showPlayer(video, playback.url())
    } catch (error) {
      if (cacheDirectory) this.releasePlaybackCache(video.id)
      if (revision === this.playbackRevision) {
        this.setPlaybackError(video.id, (error as Error).message || '无法打开在线视频。')
      }
    } finally {
      if (!opened) releasePriority()
      if (revision === this.playbackRevision) this.openingPlayback = false
    }
  }

  private searchRows(): DyVideoRow[] {
    return this.rows.map((row: ResultRow): DyVideoRow => {
      const local = this.localVideo(row.video.id)
      const task = this.downloadTask(row.video.id)
      const active = task && task.status !== 'failed' && task.status !== 'completed'
      const thumbnailPath = row.thumbnailPath ?? local?.thumbnailPath
      return { video: row.video, thumbnailPath,
        playbackError: this.playbackErrors.get(row.video.id),
        state: local ? '已下载' : undefined,
        previewState: !thumbnailPath ? (row.previewLoading ? '预览下载中' : '预览未下载') : undefined,
        action: !local && !active && this.online && this.downloads ? '下载' : undefined }
    })
  }

  private downloadedRows(): DyVideoRow[] {
    const rows: DyVideoRow[] = this.localVideos.map((entry: DyLocalVideo): DyVideoRow => ({
      video: entry.video, thumbnailPath: entry.thumbnailPath, action: '删除',
      playbackError: this.playbackErrors.get(entry.video.id)
    }))
    for (const task of this.tasks) {
      if (task.status === 'completed' || this.localVideo(task.video.id)) continue
      rows.unshift(this.taskRow(task))
    }
    return rows
  }

  private taskRow(task: DyDownloadTask): DyVideoRow {
    const row: DyVideoRow = { video: task.video }
    switch (task.status) {
      case 'queued':
        row.state = this.online && task.endpoint === this.endpoint ? '等待下载' : '等待连接原电脑'
        row.action = '删除'
        break
      case 'starting':
        row.state = '正在准备'
        break
      case 'downloading':
        row.state = task.total ? downloadSize(task.received) + ' / ' + downloadSize(task.total)
          : '已接收 ' + downloadSize(task.received)
        row.received = task.received
        row.total = task.total
        row.action = '取消'
        break
      case 'saving':
        row.state = '正在保存'
        break
      case 'failed':
        row.failed = true
        row.state = (task.error || '下载失败') + ' · 点击重试'
        row.action = '删除'
        break
    }
    return row
  }

  private openRow(row: DyVideoRow): void {
    const id = row.video.id
    const local = this.localVideo(id)
    if (local) {
      this.play(local)
    } else if (this.collectionOpen) {
      this.playRemote(row.video)
    } else {
      const task = this.downloadTask(id)
      if (task?.status === 'failed') this.downloads?.retry(task)
    }
  }

  private swipeAction(row: DyVideoRow): void {
    this.actionError = ''
    if (row.action === '下载') {
      this.downloads?.enqueue(row.video, this.endpoint)
      this.collectionOpen = false
      this.downloading = true
    } else if (row.action === '取消') {
      this.downloads?.cancel(row.video.id)
    } else if (row.action === '删除') {
      try {
        if (this.downloads) this.downloads.delete(row.video.id)
        else this.storage?.deleteDownload(row.video.id)
        this.refreshLocalVideos()
      } catch (_) {
        this.actionError = '无法删除本地视频'
      }
    }
  }

  @Builder
  private home() {
    Column({ space: CONTENT_GAP }) {
      Row({ space: CONTENT_GAP }) {
        TextInput({ placeholder: '搜索视频', text: this.keyword }).layoutWeight(1)
          .fontColor(PRIMARY_TEXT).placeholderColor(SECONDARY_TEXT).backgroundColor(SURFACE)
          .height(TOUCH_SIZE).enterKeyType(EnterKeyType.Search)
          .onChange((value: string) => { this.keyword = value }).onSubmit(() => { this.startSearch() })
        Button('搜索', { type: ButtonType.Capsule }).height(TOUCH_SIZE).fontSize(BODY_SIZE)
          .backgroundColor(ACCENT).fontColor(ACCENT_TEXT).enabled(!!this.keyword.trim())
          .onClick(() => { this.startSearch() })
      }.width('100%')
      if (this.searchError || this.collectionError) {
        Text(this.searchError || this.collectionError).fontSize(META_SIZE).fontColor(ERROR_TEXT).width('100%')
      }
      Scroll() {
        Column({ space: CONTENT_GAP }) {
          Text('集合').fontSize(BODY_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          if (this.collections.length > 0) {
            Flex({ wrap: FlexWrap.Wrap }) {
              ForEach(this.collections, (entry: DyCollectionTag) => {
                Button((entry.favorite ? '★ ' : '') + (entry.kind === 'author' ? '@' : '') + entry.name, { type: ButtonType.Capsule })
                  .height(36).padding({ left: 14, right: 14 }).constraintSize({ maxWidth: '100%' })
                  .margin({ right: CONTENT_GAP, bottom: CONTENT_GAP }).fontSize(BODY_SIZE)
                  .fontColor(entry.kind === 'author' ? ACCENT : PRIMARY_TEXT).backgroundColor(SURFACE)
                  .border({ width: 1, color: BORDER })
                  .onClick(() => { this.selectCollection(entry) })
              }, (entry: DyCollectionTag) => entry.id + ':' + entry.favorite)
            }.width('100%')
          } else {
            Text('搜索后可以在这里重新打开集合').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          }
        }.width('100%').alignItems(HorizontalAlign.Start).padding({ top: 4 })
      }.layoutWeight(1).width('100%').align(Alignment.TopStart)
    }.width('100%').constraintSize({ maxWidth: PAGE_MAX_WIDTH }).height('100%')
      .padding({ left: PAGE_INSET, right: PAGE_INSET, top: 4, bottom: 4 })
  }

  @Builder
  private localLibrary() {
    Column({ space: CONTENT_GAP }) {
      Text('离线').fontSize(18).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
        .height(TOUCH_SIZE).width('100%')
      if (this.queueError || this.actionError) {
        Text(this.queueError || this.actionError).fontSize(META_SIZE).fontColor(ERROR_TEXT).width('100%')
      }
      if (this.downloadedRows().length) {
        DyLibraryScreen({ rows: this.downloadedRows(), onOpen: row => { this.openRow(row) },
          onPlaybackError: row => { this.showPlaybackError(row) },
          onAction: row => { this.swipeAction(row) }, onAuthor: video => { this.selectAuthor(video) } })
      } else {
        Column() {
          Text('暂无已下载视频').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
        }.width('100%').layoutWeight(1).justifyContent(FlexAlign.Center)
      }
    }.width('100%').constraintSize({ maxWidth: PAGE_MAX_WIDTH }).height('100%')
      .padding({ left: PAGE_INSET, right: PAGE_INSET, top: 4, bottom: 4 })
  }

  @Builder
  private homePages() {
    Swiper() {
      Column() { this.home() }.width('100%').height('100%')
      Column() { this.localLibrary() }.width('100%').height('100%')
    }.width('100%').height('100%').index(this.downloading ? 1 : 0)
      .backgroundColor(PAGE_BACKGROUND).expandSafeArea([SafeAreaType.SYSTEM], [SafeAreaEdge.BOTTOM])
      .loop(false).indicator(false)
      .onChange((index: number) => {
        if (index === 1) this.getUIContext().getFocusController().clearFocus()
        this.actionError = ''
        this.downloading = index === 1
      })
  }

  @Builder
  private collectionContent() {
    Column({ space: CONTENT_GAP }) {
      if (this.searchError || this.actionError || this.collectionError) {
        Row({ space: CONTENT_GAP }) {
          Text(this.searchError || this.actionError || this.collectionError)
            .fontSize(META_SIZE).fontColor(ERROR_TEXT).maxLines(3).layoutWeight(1)
          if (this.searchError && this.online && this.nextPage > 0) {
            Button('重试加载').height(32).fontSize(META_SIZE).backgroundColor(SURFACE).fontColor(ACCENT)
              .onClick(() => { this.loadPage(this.nextPage) })
          }
        }.width('100%')
      }
      if (this.rows.length > 0) {
        ForEach([this.listRevision], (revision: number) => {
          DyLibraryScreen({ rows: this.searchRows(), initialIndex: this.initialIndex, onOpen: row => { this.openRow(row) },
            onPlaybackError: row => { this.showPlaybackError(row) },
            onAction: row => { this.swipeAction(row) }, onAuthor: video => { this.selectAuthor(video) },
            onVisible: (first, last) => { this.visibleRows(revision, first, last) },
            onSettled: () => { this.rememberPosition() } })
        }, (revision: number) => revision.toString())
      } else if (!this.searching && !this.searchError) {
        Text('没有找到视频').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).width('100%').padding(12)
      }
      if (this.searching) {
        Row({ space: CONTENT_GAP }) {
          LoadingProgress().width(18).height(18).color(ACCENT)
          Text('正在加载视频…').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
        }.width('100%').height(32).justifyContent(FlexAlign.Center)
      }
    }.width('100%').constraintSize({ maxWidth: PAGE_MAX_WIDTH }).layoutWeight(1)
      .padding({ left: PAGE_INSET, right: PAGE_INSET, top: 4, bottom: 4 })
  }

  @Builder
  private collectionActions() {
    Button(this.collectionFavorite ? '★' : '☆', { type: ButtonType.Capsule })
      .width(TOUCH_SIZE).height(TOUCH_SIZE).padding(0).fontSize(22).fontColor(ACCENT)
      .backgroundColor(Color.Transparent).accessibilityText(this.collectionFavorite ? '取消收藏集合' : '收藏集合')
      .onClick(() => { this.toggleFavorite() })
  }

  build() {
    Stack() {
      if (this.playing) {
        DyPlayer({ path: this.playing, title: this.playingTitle,
          onClose: () => { this.playing = '' },
          onStarted: () => { this.setPlaybackError(this.playingVideoId) },
          onError: () => {
            const message = this.playback ? this.playback.serverError() ?? '视频播放失败，请重试。' : '无法播放离线视频。'
            this.setPlaybackError(this.playingVideoId, message)
            this.playing = ''
          } })
      } else if (this.collectionOpen) {
        DyPage({ title: this.collectionName, detail: true, onBack: () => { this.collectionOpen = false },
          content: () => { this.collectionContent() }, actions: () => { this.collectionActions() } })
      } else {
        this.homePages()
      }
    }.width('100%').height('100%')
  }
}
