import { common } from '@kit.AbilityKit'
import { fileIo, picker } from '@kit.CoreFileKit'
import { image } from '@kit.ImageKit'
import { Download, DownloadError, DownloadHandle, DownloadProgress, Dy as NativeDy, DySearchPage, DyVideo,
  ResponsError } from 'liblokiworkspace.so'
import { Application, ComputerDevice } from '../app/Application'
import { NavigatorManager } from '../app/NavigatorManager'
import { ACCENT, ACCENT_TEXT, AppPage, BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PAGE_INSET,
  PAGE_MAX_WIDTH, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT, SURFACE, TOUCH_SIZE,
  setSystemColors } from '../components/AppPage'
import { StatusSubscription } from '../workspace/ServiceStatus'

interface ResultRow {
  video: DyVideo
  cover?: image.PixelMap
}

interface SaveState {
  id: string
  status: string
  received: number
  total?: number
  path?: string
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

function downloadError(error: DownloadError): string {
  if (error.kind !== 'file') return error.message
  if (error.reason === 'destination_exists') return '视频已保存到手机'
  if (error.reason === 'open_failed') return '无法在手机上创建视频文件'
  if (error.reason === 'write_failed') return '写入手机失败，请检查可用空间'
  return '无法完成手机文件保存'
}

@Entry
@Component
struct Dy {
  @State private keyword: string = ''
  @State private rows: ResultRow[] = []
  @State private saves: SaveState[] = []
  @State private page: number = 0
  @State private nextPage: number = 0
  @State private searching: boolean = false
  @State private searchError: string = ''
  @State private actionError: string = ''
  @State private online: boolean = false
  private endpoint: string = ''
  private submitted: string = ''
  private searchRevision: number = 0
  private pageRevision: number = 0
  private observer?: StatusSubscription
  private module?: NativeDy
  private downloader?: Download
  private handles: Map<string, DownloadHandle> = new Map()

  onPageShow(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    setSystemColors(context)
    if (!this.observer) this.watch(++this.pageRevision)
  }

  onPageHide(): void {
    this.pageRevision++
    this.observer?.cancel()
    this.observer = undefined
  }

  aboutToDisappear(): void {
    this.onPageHide()
    this.resetTarget()
  }

  onBackPress(): boolean {
    this.goBack()
    return true
  }

  private goBack(): void {
    AppStorage.get<NavigatorManager>('lokiNavigator')?.back()
  }

  private async watch(revision: number): Promise<void> {
    try {
      const application = AppStorage.get<Application>('lokiApplication')
      if (!application) throw new Error('手机助理尚未初始化')
      const workspace = await application.workspace.open()
      if (revision !== this.pageRevision) return
      this.module = workspace.dy()
      this.downloader = workspace.download()
      const observer = await application.watchDevices((devices: ComputerDevice[]) => {
        if (revision !== this.pageRevision) return
        const active = devices.find((device: ComputerDevice) => device.active)
        const endpoint = active?.endpoint_id ?? ''
        if (this.endpoint !== endpoint) this.resetTarget()
        this.endpoint = endpoint
        this.online = active?.status === 'online'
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
    this.searching = false
    this.rows = []
    this.saves = []
    this.page = 0
    this.nextPage = 0
    this.submitted = ''
    this.searchError = ''
    this.actionError = ''
    this.handles.forEach((handle: DownloadHandle) => handle.cancel())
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
    if (!this.online || !module || !downloader || !/^\d+$/.test(video.id)) return
    const endpoint = this.endpoint
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    const directory = context.filesDir + '/dy'
    const path = directory + '/' + video.id + '.mp4'
    this.actionError = ''
    try {
      if (!fileIo.accessSync(directory)) fileIo.mkdirSync(directory)
      if (fileIo.accessSync(path)) {
        this.updateSave({ id: video.id, status: 'saved', path, received: 0 })
        return
      }
    } catch (_) {
      this.actionError = '无法创建手机下载目录'
      return
    }
    this.updateSave({ id: video.id, status: 'starting', received: 0 })
    module.startDownload(endpoint, video.id, ticket => {
      if (endpoint !== this.endpoint || this.saveState(video.id)?.status !== 'starting') return
      this.updateSave({ id: video.id, status: 'loading', received: 0 })
      const handle = downloader.downloadToFile(ticket.download_id, path, (progress: DownloadProgress) => {
        if (endpoint === this.endpoint && this.saveState(video.id)?.status === 'loading') {
          this.updateSave({ id: video.id, status: 'loading', received: progress.received_bytes, total: progress.total_bytes })
        }
      }, file => {
        if (endpoint !== this.endpoint) return
        this.handles.delete(video.id)
        this.updateSave({ id: video.id, status: 'saved', received: file.bytes_written, path: file.path })
      }, error => {
        if (endpoint !== this.endpoint) return
        this.handles.delete(video.id)
        if (error.kind === 'file' && error.reason === 'destination_exists') {
          this.updateSave({ id: video.id, status: 'saved', received: 0, path })
          return
        }
        this.updateSave({ id: video.id, status: 'failed', received: 0 })
        if (error.kind !== 'cancelled') this.actionError = downloadError(error)
      })
      this.handles.set(video.id, handle)
    }, error => {
      if (endpoint === this.endpoint) {
        this.updateSave({ id: video.id, status: 'failed', received: 0 })
        this.actionError = error.message
      }
    })
  }

  private async exportFile(path: string, id: string): Promise<void> {
    try {
      const context = this.getUIContext().getHostContext()
      if (!context) throw new Error('无法取得应用上下文')
      const options = new picker.DocumentSaveOptions()
      options.newFileNames = [id + '.mp4']
      const targets = await new picker.DocumentViewPicker(context).save(options)
      if (!targets.length) return
      const target = await fileIo.open(targets[0], fileIo.OpenMode.WRITE_ONLY | fileIo.OpenMode.TRUNC)
      try {
        await fileIo.copyFile(path, target.fd)
      } finally {
        await fileIo.close(target)
      }
    } catch (_) {
      this.actionError = '无法将视频导出到所选位置'
    }
  }

  @Builder
  private saveButton(video: DyVideo, state: SaveState | undefined) {
    if (state?.status === 'saved') {
      Button('导出', { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
        .backgroundColor(SURFACE).height(TOUCH_SIZE).onClick(() => {
          if (state?.path) this.exportFile(state.path, video.id)
        })
    } else if (state?.status === 'loading' || state?.status === 'starting') {
      Button(state.received > 0 ? formatDownloaded(state.received) : '准备中',
        { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
        .backgroundColor(SURFACE).height(TOUCH_SIZE).enabled(state.status === 'loading')
        .accessibilityDescription('下载中，点击取消')
        .onClick(() => { this.handles.get(video.id)?.cancel() })
    } else {
      Button('下载', { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
        .backgroundColor(SURFACE).height(TOUCH_SIZE).enabled(this.online)
        .onClick(() => { this.download(video) })
    }
  }

  @Builder
  private result(row: ResultRow) {
    Column({ space: 4 }) {
      Stack({ alignContent: Alignment.BottomEnd }) {
        if (row.cover) {
          Image(row.cover).width('100%').height('100%').objectFit(ImageFit.Cover)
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
        this.saveButton(row.video, this.saveState(row.video.id))
      }.width('100%')
    }.width('100%').alignItems(HorizontalAlign.Start)
  }

  @Builder
  private screen() {
    Column({ space: CONTENT_GAP }) {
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
              this.result(row)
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
    }.width('100%').constraintSize({ maxWidth: SEARCH_PAGE_WIDTH }).layoutWeight(1)
      .padding({ left: PAGE_INSET, right: PAGE_INSET, top: PAGE_INSET, bottom: 4 })
  }

  build() {
    Stack() {
      AppPage({ title: $r('app.string.dy_title'), onBack: () => { this.goBack() }, content: () => { this.screen() } })
    }.width('100%').height('100%')
  }
}
