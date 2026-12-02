import { common } from '@kit.AbilityKit'
import { Dy as NativeDy, DyCollection, DyCollectionKey, DyCollectionSnapshot, DyCollectionSubscription,
  DyCollectionSummary, DyDownloadTask, DyLocalVideo, DyPlayback, DyVideo } from 'liblokiworkspace.so'
import { ACCENT, ACCENT_TEXT, DyPage, BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PAGE_BACKGROUND, PAGE_INSET,
  PAGE_MAX_WIDTH, PRIMARY_TEXT, SECONDARY_TEXT, SURFACE, TOUCH_SIZE,
  setSystemColors } from './DyPage'
import { DyPlayer } from './DyPlayer'
import { DyLibraryScreen, DyVideoRow } from './DyLibraryScreen'

function downloadSize(bytes: number): string {
  return (bytes / 1048576).toFixed(1) + ' MB'
}

@Component
export struct DyScreen {
  @Prop @Watch('visibilityChanged') visible: boolean = false
  @Link @Watch('playingChanged') playing: string
  @Link downloading: boolean
  @Link @Watch('collectionOpenChanged') collectionOpen: boolean
  connect: () => Promise<NativeDy> = async () => { throw new Error('手机助理尚未初始化') }
  @State private keyword: string = ''
  @State private tasks: DyDownloadTask[] = []
  @State private localVideos: DyLocalVideo[] = []
  @State private queueError: string = ''
  @State private collections: DyCollectionSummary[] = []
  @State private collectionCount: number = 0
  @State private collection: DyCollectionSnapshot | undefined = undefined
  @State private collectionError: string = ''
  @State private listRevision: number = 0
  @State private initialIndex: number = 0
  @State private searching: boolean = false
  @State private searchError: string = ''
  @State private actionError: string = ''
  @State private online: boolean = false
  @State private playingTitle: string = ''
  @State private playbackErrors: Map<string, string> = new Map()
  private openingPlayback: boolean = false
  private playbackRevision: number = 0
  private playingVideoId: string = ''
  private pageRevision: number = 0
  private observer?: DyCollectionSubscription
  private collectionObserver?: DyCollectionSubscription
  private module?: NativeDy
  private current?: DyCollection
  private playback?: DyPlayback

  private visibilityChanged(): void {
    if (this.visible) this.show()
    else this.hide()
  }

  aboutToAppear(): void {
    if (this.visible) this.show()
  }

  aboutToDisappear(): void {
    this.hide()
    this.playing = ''
    this.collectionOpen = false
  }

  private async show(): Promise<void> {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    setSystemColors(context)
    if (this.observer) return
    const revision = ++this.pageRevision
    try {
      const module = await this.connect()
      if (revision !== this.pageRevision) return
      this.module = module
      this.updateLibrary(module)
      this.observer = module.subscribe(() => {
        if (revision === this.pageRevision) this.updateLibrary(module)
      })
      if (this.current) {
        this.current.setEnabled(!this.playing)
        this.observeCollection(this.current)
      }
    } catch (error) {
      if (revision === this.pageRevision) this.collectionError = (error as Error).message
    }
  }

  private hide(): void {
    this.pageRevision++
    this.playbackRevision++
    this.openingPlayback = false
    this.observer?.cancel()
    this.observer = undefined
    this.collectionObserver?.cancel()
    this.collectionObserver = undefined
    this.current?.setEnabled(false)
  }

  private updateLibrary(module: NativeDy): void {
    this.online = module.online()
    const collections = module.collections()
    this.collections = collections.items
    this.collectionCount = collections.total_count
    this.collectionError = collections.error ?? ''
    const offline = module.offlineVideos()
    this.tasks = offline.tasks
    this.localVideos = offline.videos
    this.queueError = offline.error ?? ''
  }

  private collectionOpenChanged(): void {
    if (this.collectionOpen) return
    this.playbackRevision++
    this.openingPlayback = false
    this.collectionObserver?.cancel()
    this.collectionObserver = undefined
    this.current?.setEnabled(false)
    this.current = undefined
    this.collection = undefined
    this.searching = false
    this.searchError = ''
    this.actionError = ''
  }

  private startSearch(): void {
    const keyword = this.keyword.trim()
    if (!keyword) return
    this.getUIContext().getFocusController().clearFocus()
    this.openCollection({ kind: 'search', keyword })
  }

  private selectAuthor(video: DyVideo): void {
    if (video.author_id) {
      const key = this.collection?.key
      if (key?.kind === 'author' && key.author_id === video.author_id) return
      this.openCollection({ kind: 'author', author_id: video.author_id })
    } else if (video.author) {
      this.openCollection({ kind: 'legacy_author', name: video.author })
    }
  }

  private openCollection(key: DyCollectionKey): void {
    if (!this.module) return
    try {
      const current = this.module.openCollection(key)
      this.current?.setEnabled(false)
      this.collectionObserver?.cancel()
      this.current = current
      const snapshot = current.snapshot()
      this.initialIndex = snapshot.position
      this.updateCollection(snapshot)
      this.listRevision++
      this.collectionOpen = true
      this.actionError = ''
      this.observeCollection(current)
    } catch (error) {
      this.searchError = (error as Error).message
    }
  }

  private observeCollection(current: DyCollection): void {
    const revision = this.listRevision
    this.collectionObserver = current.subscribe(snapshot => {
      if (revision === this.listRevision && this.collectionOpen && this.visible) this.updateCollection(snapshot)
    })
  }

  private updateCollection(snapshot: DyCollectionSnapshot): void {
    this.collection = snapshot
    this.searching = snapshot.loading
    this.searchError = snapshot.error ?? snapshot.storage_error ?? ''
  }

  private setViewport(revision: number, first: number, last: number): void {
    if (revision === this.listRevision && this.visible && !this.playing && first >= 0 && last >= first) {
      this.current?.setViewport({ first, last, forward: false })
    }
  }

  private forwardScroll(revision: number): void {
    if (revision === this.listRevision && this.visible && !this.playing) this.current?.forwardScroll()
  }

  private settle(): void {
    try {
      this.current?.settle()
    } catch (error) {
      this.actionError = (error as Error).message
    }
  }

  private toggleFavorite(): void {
    try {
      this.current?.setFavorite(!this.collection?.favorite)
    } catch (error) {
      this.actionError = (error as Error).message
    }
  }

  private localVideo(id: string): DyLocalVideo | undefined {
    return this.localVideos.find(entry => entry.video.id === id)
  }

  private downloadTask(id: string): DyDownloadTask | undefined {
    return this.tasks.find(task => task.video.id === id)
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
      this.initialIndex = this.current?.snapshot().position ?? 0
      this.current?.setEnabled(false)
    } else {
      this.playingVideoId = ''
      this.playback?.close()
      this.playback = undefined
      this.current?.setEnabled(this.visible)
    }
  }

  private async play(video: DyVideo): Promise<void> {
    if (!this.module || this.openingPlayback) return
    const revision = ++this.playbackRevision
    this.openingPlayback = true
    this.current?.setEnabled(false)
    try {
      const playback = await this.module.openPlayback(video.id)
      if (revision !== this.playbackRevision) {
        playback.close()
        return
      }
      this.playback = playback
      this.playingVideoId = video.id
      this.playingTitle = video.title
      this.playing = playback.url()
    } catch (error) {
      if (revision === this.playbackRevision) {
        this.setPlaybackError(video.id, (error as Error).message || '无法播放视频')
        this.current?.setEnabled(this.visible)
      }
    } finally {
      if (revision === this.playbackRevision) this.openingPlayback = false
    }
  }

  private searchRows(): DyVideoRow[] {
    return (this.collection?.rows ?? []).map((row): DyVideoRow => {
      const local = this.localVideo(row.video.id)
      const task = this.downloadTask(row.video.id)
      const active = task && task.status !== 'failed' && task.status !== 'completed'
      return { video: row.video, thumbnailPath: row.thumbnail_path ?? undefined,
        playbackError: this.playbackErrors.get(row.video.id),
        state: local ? '已下载' : undefined,
        previewState: row.preview_loading ? '预览下载中' : '预览未下载',
        action: !local && !active && this.online ? '下载' : undefined }
    })
  }

  private downloadedRows(): DyVideoRow[] {
    const rows: DyVideoRow[] = this.localVideos.map((entry: DyLocalVideo): DyVideoRow => ({
      video: entry.video, thumbnailPath: entry.thumbnail_path ?? undefined, action: '删除',
      playbackError: this.playbackErrors.get(entry.video.id)
    }))
    for (const task of this.tasks) {
      if (task.status === 'completed' || this.localVideo(task.video.id)) continue
      rows.unshift(this.taskRow(task))
    }
    return rows
  }

  private taskRow(task: DyDownloadTask): DyVideoRow {
    const row: DyVideoRow = { video: task.video, thumbnailPath: task.thumbnail_path ?? undefined }
    switch (task.status) {
      case 'queued':
        row.state = task.waiting_for_connection ? '等待连接原电脑' : '等待下载'
        row.action = '删除'
        break
      case 'starting':
        row.state = '正在准备'
        break
      case 'downloading':
        row.state = task.total ? downloadSize(task.received) + ' / ' + downloadSize(task.total)
          : '已接收 ' + downloadSize(task.received)
        row.received = task.received
        row.total = task.total ?? undefined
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
    if (this.collectionOpen || this.localVideo(id)) {
      this.play(row.video)
    } else if (row.failed) {
      try {
        this.module?.retryDownload(id)
      } catch (error) {
        this.actionError = (error as Error).message
      }
    }
  }

  private swipeAction(row: DyVideoRow): void {
    this.actionError = ''
    try {
      if (row.action === '下载') {
        this.module?.download(row.video.id)
        this.collectionOpen = false
        this.downloading = true
      } else if (row.action === '取消') {
        this.module?.cancelDownload(row.video.id)
      } else if (row.action === '删除') {
        this.module?.deleteDownload(row.video.id)
      }
    } catch (error) {
      this.actionError = (error as Error).message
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
          Text('集合' + (this.collectionCount ? ' ' + this.collectionCount : '')).fontSize(BODY_SIZE).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          if (this.collections.length > 0) {
            Flex({ wrap: FlexWrap.Wrap }) {
              ForEach(this.collections, (entry: DyCollectionSummary) => {
                Button((entry.favorite ? '★ ' : '') + (entry.key.kind !== 'search' ? '@' : '') + entry.name, { type: ButtonType.Capsule })
                  .height(36).padding({ left: 14, right: 14 }).constraintSize({ maxWidth: '100%' })
                  .margin({ right: CONTENT_GAP, bottom: CONTENT_GAP }).fontSize(BODY_SIZE)
                  .fontColor(entry.key.kind !== 'search' ? ACCENT : PRIMARY_TEXT).backgroundColor(SURFACE)
                  .border({ width: 1, color: BORDER })
                  .onClick(() => { this.openCollection(entry.key) })
              }, (entry: DyCollectionSummary) => JSON.stringify([entry.key, entry.name, entry.favorite]))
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
          if (this.searchError && this.online && this.collection?.can_retry) {
            Button('重试加载').height(32).fontSize(META_SIZE).backgroundColor(SURFACE).fontColor(ACCENT)
              .onClick(() => { this.current?.retry() })
          }
        }.width('100%')
      }
      if ((this.collection?.rows.length ?? 0) > 0) {
        ForEach([this.listRevision], (revision: number) => {
          DyLibraryScreen({ rows: this.searchRows(), initialIndex: this.initialIndex, onOpen: row => { this.openRow(row) },
            onPlaybackError: row => { this.showPlaybackError(row) },
            onAction: row => { this.swipeAction(row) }, onAuthor: video => { this.selectAuthor(video) },
            onVisible: (first, last) => { this.setViewport(revision, first, last) },
            onForwardScroll: () => { this.forwardScroll(revision) },
            onSettled: () => { this.settle() } })
        }, (revision: number) => revision.toString())
      } else if (!this.searching && !this.searchError) {
        Text(this.online ? '没有找到视频' : '请连接电脑后加载视频')
          .fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT).width('100%').padding(12)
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
    Button(this.collection?.favorite ? '★' : '☆', { type: ButtonType.Capsule })
      .width(TOUCH_SIZE).height(TOUCH_SIZE).padding(0).fontSize(22).fontColor(ACCENT)
      .backgroundColor(Color.Transparent).accessibilityText(this.collection?.favorite ? '取消收藏集合' : '收藏集合')
      .onClick(() => { this.toggleFavorite() })
  }

  build() {
    Stack() {
      if (this.playing) {
        DyPlayer({ path: this.playing, title: this.playingTitle,
          onClose: () => { this.playing = '' },
          onStarted: () => { this.setPlaybackError(this.playingVideoId) },
          onError: () => {
            const message = this.playback?.serverError() ??
              (this.playing.startsWith('http://127.0.0.1:') ? '视频播放失败，请重试。' : '无法播放离线视频。')
            this.setPlaybackError(this.playingVideoId, message)
            this.playing = ''
          } })
      } else if (this.collectionOpen) {
        DyPage({ title: this.collection?.name ?? '', detail: true, onBack: () => { this.collectionOpen = false },
          content: () => { this.collectionContent() }, actions: () => { this.collectionActions() } })
      } else {
        this.homePages()
      }
    }.width('100%').height('100%')
  }
}
