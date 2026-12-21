import { common } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { Reader as NativeReader, ReaderBook, ReaderContent, ReaderChapter } from 'liblokiworkspace.so'

export interface ReaderHost {
  openReader(): Promise<NativeReader>
  openEncrypted(reader: NativeReader, id: string): Promise<ReaderContent>
}

const INK = '#242322'
const MUTED = '#77746E'
const ACCENT = '#F07934'
const PAPER = ['#EDE9DC', '#FFFFFF', '#242621']
const TEXT = ['#373737', '#262626', '#D9D9CC']
const READER_HINT = ['#A6A397', '#989898', '#93948A']
const READER_MARGIN = 22
const READER_TEXT_TOP = 58
const READER_FOOTER_HEIGHT = 41
const READER_FONT = 'sans-serif'
const BACK_GESTURE_MARGIN = 24

enum ReaderScreen { Shelf, Reader }

interface ChapterPages {
  title: string
  pages: string[]
  offsets: number[]
}

interface PageTurn {
  direction: number
  chapter: number
  page: number
  layout: ChapterPages
}

@Entry({ routeName: 'Reader' })
@Component
struct ReaderPage {
  @State private screen: ReaderScreen = ReaderScreen.Shelf
  @State private search: string = ''
  @State private grid: boolean = true
  @State private local: ReaderBook[] = []
  @State private syncing: boolean = false
  @State private downloadingId: string = ''
  @State private fontSize: number = 22.8
  @State private theme: number = 0
  @State private tools: boolean = false
  @State private panel: string = ''
  @State private chapter: number = 0
  @State private page: number = 0
  @State private chapterPages: ChapterPages = { title: '', pages: [''], offsets: [0] }
  @State private bookTitle: string = ''
  @State private incomingPage: PageTurn | undefined = undefined
  @State private pageTranslation: number = 0
  @State private backGestureLeft: number = BACK_GESTURE_MARGIN
  @State private backGestureRight: number = BACK_GESTURE_MARGIN
  private library?: NativeReader
  private host?: ReaderHost
  private openingBook: boolean = false
  private openVersion: number = 0
  private downloadTimer: number = -1
  private reading?: ReaderBook
  private content?: ReaderContent
  private queryVersion: number = 0
  private readerWidth: number = 360
  private readerHeight: number = 809
  private readerWindow?: window.Window
  private draggingPage: boolean = false
  private settlingPage: boolean = false
  private turnVersion: number = 0

  aboutToAppear(): void {
    void this.loadLibrary()
  }

  aboutToDisappear(): void {
    this.openVersion++
    this.queryVersion++
    this.openingBook = false
    this.stopDownloadProgress()
    this.clearReading()
    this.switchScreen(ReaderScreen.Shelf)
  }

  private async loadLibrary(): Promise<void> {
    try {
      const host = this.getUIContext().getSharedLocalStorage()?.get<ReaderHost>('readerHost')
      if (!host) {
        throw new Error('书架入口未配置')
      }
      this.host = host
      this.library = await host.openReader()
      const preferences = await this.library.preferences()
      this.fontSize = preferences.font_size
      this.theme = preferences.theme
      await this.reloadShelf()
    } catch {
      this.toast('本地书柜无法读取')
    }
  }

  private async applyReaderWindow(): Promise<void> {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext
      const main = await window.getLastWindow(context)
      this.readerWindow = main
      const reading = this.screen === ReaderScreen.Reader
      await main.setWindowLayoutFullScreen(reading)
      await main.setWindowSystemBarEnable(reading ? ['navigation'] : ['status', 'navigation'])
      await main.setWindowSystemBarProperties({
        statusBarColor: '#FFFFFF',
        statusBarContentColor: INK,
        navigationBarColor: reading ? PAPER[this.theme] : '#FFFFFF',
        navigationBarContentColor: reading ? READER_HINT[this.theme] : MUTED
      })
      if (reading) this.updateBackGestureMargins()
    } catch {
      // 窗口不可用时仍保留阅读内容和设置。
    }
  }

  private updateBackGestureMargins(): void {
    try {
      const area = this.readerWindow?.getWindowAvoidArea(window.AvoidAreaType.TYPE_SYSTEM_GESTURE)
      const ui = this.getUIContext()
      this.backGestureLeft = Math.max(BACK_GESTURE_MARGIN, ui.px2vp(area?.leftRect.width ?? 0))
      this.backGestureRight = Math.max(BACK_GESTURE_MARGIN, ui.px2vp(area?.rightRect.width ?? 0))
    } catch {
      this.backGestureLeft = BACK_GESTURE_MARGIN
      this.backGestureRight = BACK_GESTURE_MARGIN
    }
  }

  private lineHeight(): number {
    return this.fontSize * 1.96
  }

  private toast(message: string): void {
    try { this.getUIContext().getPromptAction().showToast({ message }) } catch {}
  }

  private async reloadShelf(showError: boolean = true): Promise<void> {
    if (!this.library) {
      return
    }
    const version = ++this.queryVersion
    try {
      const books = await this.library.list(this.search)
      if (version === this.queryVersion) {
        this.local = books
      }
    } catch {
      if (showError && version === this.queryVersion) {
        this.toast('本地书柜无法读取')
      }
    }
  }

  private async sync(): Promise<void> {
    if (!this.library || this.syncing) {
      return
    }
    this.syncing = true
    try {
      const result = await this.library.sync()
      const changes: string[] = []
      if (result.updated > 0) changes.push('已同步 ' + result.updated + ' 本')
      if (result.removed > 0) changes.push('已移除 ' + result.removed + ' 本')
      if (result.failed > 0) changes.push('有 ' + result.failed + ' 项缓存未能清理')
      await this.reloadShelf()
      this.toast(changes.length > 0 ? changes.join('，') : '书籍已是最新')
    } catch (error) {
      this.toast((error as Error).message || '书籍同步失败')
    } finally {
      this.syncing = false
    }
  }

  private switchScreen(screen: ReaderScreen): void {
    this.search = ''
    this.screen = screen
  }

  private async open(id: string): Promise<void> {
    const library = this.library
    const host = this.host
    const entry = this.local.find((book: ReaderBook) => book.id === id)
    if (!library || !host || !entry || this.openingBook) {
      return
    }
    this.openingBook = true
    const version = ++this.openVersion
    if (!entry.downloaded) {
      this.downloadingId = id
      this.downloadTimer = setInterval(() => { void this.reloadShelf(false) }, 150)
    }
    try {
      let content: ReaderContent | null
      if (entry.downloaded) {
        content = entry.encrypted ? await host.openEncrypted(library, id) : await library.open(id)
      } else {
        content = await library.download(id)
        if (version !== this.openVersion) return
        this.stopDownloadProgress()
        void this.reloadShelf(false)
        if (content === null) content = await host.openEncrypted(library, id)
      }
      if (version !== this.openVersion) return
      this.content = content
      this.reading = entry
      this.bookTitle = content.title
      this.chapter = Math.max(0, Math.min(content.chapter, content.chapters.length - 1))
      this.restorePage(content.offset)
      this.tools = false
      this.panel = ''
      this.screen = ReaderScreen.Reader
      this.applyReaderWindow()
      this.savePosition()
    } catch (error) {
      if (version === this.openVersion) {
        this.toast((error as Error).message || '无法打开书籍，点按书目重试')
      }
    } finally {
      if (version === this.openVersion) {
        if (this.downloadingId !== '') {
          this.stopDownloadProgress()
          void this.reloadShelf(false)
        }
        this.openingBook = false
      }
    }
  }

  private stopDownloadProgress(): void {
    if (this.downloadTimer >= 0) {
      clearInterval(this.downloadTimer)
      this.downloadTimer = -1
    }
    this.downloadingId = ''
  }

  private downloadPercent(entry: ReaderBook): number {
    return entry.download_total > 0
      ? Math.min(100, Math.floor(entry.downloaded_bytes * 100 / entry.download_total))
      : 0
  }

  private shelfKey(entry: ReaderBook): string {
    return entry.id + ':' + entry.title + ':' + entry.author + ':' + entry.downloaded + ':' + entry.downloading +
      ':' + entry.encrypted + ':' + (entry.download_total > 0) + ':' + this.downloadPercent(entry)
  }

  private paginate(current: ReaderChapter): ChapterPages {
    const units = Math.max(8, (this.readerWidth - 2 * READER_MARGIN) / this.fontSize)
    const lines = Math.max(1, Math.floor((this.readerHeight - READER_TEXT_TOP - READER_FOOTER_HEIGHT) /
      this.lineHeight()))
    const pages: string[] = []
    const offsets: number[] = []
    let start: number = 0
    let row: number = 1
    let columns: number = 0
    for (let index = 0; index < current.text.length;) {
      const code = current.text.codePointAt(index) ?? 0
      const lineBreak = code === 10 || code === 13
      const length = code > 0xFFFF || (code === 13 && current.text.charCodeAt(index + 1) === 10) ? 2 : 1
      const width = code < 128 ? 0.55 : 1
      if (lineBreak || columns + width > units) {
        row++
        columns = 0
      }
      if (row > lines) {
        pages.push(current.text.slice(start, index))
        offsets.push(start)
        start = lineBreak ? index + length : index
        row = 1
      }
      if (!lineBreak) {
        columns += width
      }
      index += length
    }
    if (start < current.text.length || pages.length === 0) {
      pages.push(current.text.slice(start))
      offsets.push(start)
    }
    return { title: current.title, pages, offsets }
  }

  private restorePage(offset: number): void {
    this.clearTurn()
    const current = this.content?.chapters[this.chapter]
    if (!current) return
    this.chapterPages = this.paginate(current)
    const offsets = this.chapterPages.offsets
    this.page = Math.max(0, offsets.findIndex((position: number, index: number) =>
      position <= offset && (index === offsets.length - 1 || offsets[index + 1] > offset)))
  }

  private savePosition(): void {
    if (this.reading && this.library) {
      try {
        this.library.position(this.reading.id, this.chapter, this.chapterPages.offsets[this.page])
      } catch {
        this.toast('阅读进度保存失败')
      }
    }
  }

  private adjacentPage(direction: number): PageTurn | undefined {
    const next = this.page + direction
    if (next >= 0 && next < this.chapterPages.pages.length) {
      return { direction, chapter: this.chapter, page: next, layout: this.chapterPages }
    }
    const chapter = this.chapter + direction
    const target = this.content?.chapters[chapter]
    if (!target) return undefined
    const layout = this.paginate(target)
    return { direction, chapter, page: direction > 0 ? 0 : layout.pages.length - 1, layout }
  }

  private clearTurn(): void {
    this.turnVersion++
    this.draggingPage = false
    this.settlingPage = false
    this.pageTranslation = 0
    this.incomingPage = undefined
  }

  private settleTurn(advance: boolean): void {
    const target = this.incomingPage
    if (!target || this.settlingPage) return
    this.settlingPage = true
    const version = ++this.turnVersion
    const destination = advance ? -target.direction * this.readerWidth : 0
    const finish = () => {
      if (version !== this.turnVersion) return
      if (advance) {
        this.chapter = target.chapter
        this.chapterPages = target.layout
        this.page = target.page
        this.savePosition()
      }
      this.clearTurn()
    }
    if (this.pageTranslation === destination) {
      finish()
      return
    }
    this.getUIContext().animateTo({
      duration: advance ? 220 : 160,
      curve: Curve.EaseOut,
      onFinish: finish
    }, () => {
      this.pageTranslation = destination
    })
  }

  private turn(direction: number): void {
    if (this.draggingPage || this.settlingPage || this.panel === 'contents') return
    this.incomingPage = this.adjacentPage(direction)
    this.settleTurn(true)
  }

  private dragPage(offset: number): void {
    if (!this.draggingPage) return
    const direction = offset < 0 ? 1 : -1
    if (direction !== this.incomingPage?.direction) {
      this.incomingPage = this.adjacentPage(direction)
    }
    this.pageTranslation = this.incomingPage
      ? Math.max(-this.readerWidth, Math.min(this.readerWidth, offset)) : 0
  }

  private endDrag(event: GestureEvent): void {
    if (!this.draggingPage) return
    this.dragPage(event.offsetX)
    this.draggingPage = false
    const distance = Math.abs(this.pageTranslation)
    const fast = distance >= 16 && Math.abs(event.velocityX) >= 600 && event.velocityX * this.pageTranslation > 0
    this.settleTurn(distance >= Math.min(88, this.readerWidth * 0.25) || fast)
  }

  private pickChapter(index: number): void {
    this.chapter = index
    this.restorePage(0)
    this.panel = ''
    this.tools = false
    this.savePosition()
  }

  private style(size: number, theme: number): void {
    const offset = this.chapterPages.offsets[this.page]
    this.fontSize = size
    this.theme = theme
    this.restorePage(offset)
    this.applyReaderWindow()
    if (this.library) {
      this.library.setPreferences(size, theme)
      this.savePosition()
    }
  }

  private back(): void {
    if (this.screen === ReaderScreen.Reader && this.panel) {
      this.panel = ''
      return
    }
    if (this.screen === ReaderScreen.Reader) {
      this.savePosition()
    }
    this.clearReading()
    this.switchScreen(ReaderScreen.Shelf)
    void this.reloadShelf()
    this.applyReaderWindow()
  }

  private clearReading(): void {
    this.clearTurn()
    this.reading = undefined
    this.content = undefined
    this.bookTitle = ''
    this.chapter = 0
    this.page = 0
    this.chapterPages = { title: '', pages: [''], offsets: [0] }
  }

  onBackPress(): boolean {
    if (this.screen === ReaderScreen.Shelf) {
      return false
    }
    this.back()
    return true
  }

  @Builder private action(label: string, run: () => void) {
    Text(label).fontSize(15).fontColor(INK).height(44)
      .padding({ left: 10, right: 10 }).onClick(run)
  }

  @Builder private empty(title: string) {
    Text(title).fontSize(17).fontColor(MUTED).width('100%').textAlign(TextAlign.Center)
      .padding({ top: 150, bottom: 100 })
  }

  @Builder private cover(entry: ReaderBook, height: number) {
    Stack({ alignContent: Alignment.Bottom }) {
      Column() {
        Divider().color('#D9BBA2').width(24).margin({ bottom: 14 })
        Text(entry.title).fontSize(14).fontColor('#725343').textAlign(TextAlign.Center).maxLines(3)
      }.justifyContent(FlexAlign.Center).width('100%').height('100%').padding(8)
      if (entry.downloading || this.downloadingId === entry.id) {
        Progress({ value: this.downloadPercent(entry), total: 100, type: ProgressType.Linear })
          .style({ strokeWidth: 4, strokeRadius: 0 })
          .color(ACCENT).backgroundColor('#E0C6B0').width('100%')
          .accessibilityText(entry.download_total > 0 ? '正在下载 ' + this.downloadPercent(entry) + '%' : '正在下载')
          .hitTestBehavior(HitTestMode.None)
      } else if (!entry.downloaded) {
        Row() {
          Blank()
          SymbolGlyph($r('sys.symbol.arrow_down')).fontSize(12).fontColor([MUTED]).accessibilityText('尚未下载')
        }.width('100%').padding({ right: 5, bottom: 5 }).hitTestBehavior(HitTestMode.None)
      }
    }.width('100%').height(height).backgroundColor('#F4E7D8').borderRadius(3).clip(true)
  }

  @Builder private shelfGrid() {
    Grid() {
      ForEach(this.local, (entry: ReaderBook) => {
        GridItem() {
          Column({ space: 6 }) {
            this.cover(entry, 140)
            Text(entry.title).width('100%').maxLines(2)
              .textOverflow({ overflow: TextOverflow.Ellipsis }).fontSize(13).fontColor(INK)
          }.alignItems(HorizontalAlign.Start).width('100%')
            .onClick(() => void this.open(entry.id))
        }
      }, (entry: ReaderBook) => this.shelfKey(entry))
    }.columnsTemplate('1fr 1fr 1fr').columnsGap(17).rowsGap(19)
      .padding({ left: 18, right: 18, top: 12, bottom: 16 }).width('100%')
  }

  @Builder private shelfList() {
    List() {
      ForEach(this.local, (entry: ReaderBook) => {
        ListItem() {
          Row({ space: 13 }) {
            Column() { this.cover(entry, 64) }.width(46)
            Column({ space: 5 }) {
              Text(entry.title).fontSize(16).fontColor(INK).maxLines(1)
              Text(entry.author).fontSize(13).fontColor(MUTED).maxLines(1)
            }.layoutWeight(1).alignItems(HorizontalAlign.Start)
            Text('›').fontSize(18).fontColor(MUTED)
          }.width('100%').padding({ top: 10, bottom: 10 })
            .onClick(() => void this.open(entry.id))
        }
      }, (entry: ReaderBook) => this.shelfKey(entry))
    }.divider({ strokeWidth: 1, color: '#EFEDE9' }).width('100%').padding({ left: 18, right: 18 })
  }

  @Builder private bookshelf() {
    Column() {
      Row() {
        Text('书架').fontSize(27).fontWeight(FontWeight.Bold).fontColor(INK).layoutWeight(1)
        Text(this.grid ? '▤' : '▦').fontSize(19).fontColor(INK).height(44)
          .padding({ left: 10, right: 10 }).accessibilityText(this.grid ? '切换列表' : '切换网格')
          .onClick(() => { this.grid = !this.grid })
      }.height(56).width('100%').padding({ left: 18, right: 8 })
      Search({ value: this.search, placeholder: '搜索书名、作者' }).height(35)
        .margin({ left: 18, right: 18, bottom: 9 }).backgroundColor('#F4F3F1')
        .onChange((value: string) => { this.search = value; void this.reloadShelf() })
      Refresh({ refreshing: this.syncing }) {
        if (!this.local.length) {
          Scroll() {
            this.empty(this.search.trim() ? '没有找到匹配的书籍' : '下拉同步书籍')
          }
        } else if (this.grid) {
          this.shelfGrid()
        } else {
          this.shelfList()
        }
      }.layoutWeight(1).width('100%').onRefreshing(() => { void this.sync() })
    }.height('100%').width('100%').backgroundColor(Color.White)
  }

  @Builder private readerButton(label: string, run: () => void) {
    Text(label).fontSize(14).fontColor(Color.White).height(43)
      .padding({ left: 12, right: 12 }).onClick(run)
  }

  @Builder private readerTools() {
    Column() {
      Row() {
        this.readerButton('‹ 返回', () => this.back())
        Text(this.bookTitle).fontSize(14).fontColor(Color.White).maxLines(1).layoutWeight(1)
      }.width('100%').backgroundColor('#252B2C')
      Blank()
      if (this.panel === 'style') {
        Row({ space: 12 }) {
          this.readerButton('A−', () => this.style(Math.max(15, this.fontSize - 1), this.theme))
          Text(this.fontSize.toFixed(1).replace(/\.0$/, '')).fontColor(Color.White).fontSize(15)
          this.readerButton('A+', () => this.style(Math.min(32, this.fontSize + 1), this.theme))
          Blank()
          ForEach(PAPER, (color: string, index: number) => {
            Circle({ width: 30, height: 30 }).fill(color).stroke('#7C7D79').strokeWidth(1)
              .onClick(() => this.style(this.fontSize, index))
          }, (color: string) => color)
        }.padding({ left: 12, right: 18, top: 6, bottom: 8 }).width('100%').backgroundColor('#252B2C')
      }
      Row() {
        this.readerButton('上一页', () => this.turn(-1))
        Slider({ value: this.page, min: 0, max: Math.max(1, this.chapterPages.pages.length - 1), step: 1 })
          .layoutWeight(1).selectedColor(ACCENT).onChange((value: number) => {
            this.clearTurn()
            this.page = Math.min(Math.round(value), this.chapterPages.pages.length - 1)
            this.savePosition()
          })
        this.readerButton('下一页', () => this.turn(1))
      }.width('100%').backgroundColor('#252B2C')
      Row() {
        this.readerButton('☰ 目录', () => { this.panel = 'contents' })
        Blank()
        this.readerButton('Aa 字号', () => { this.panel = this.panel === 'style' ? '' : 'style' })
        Blank()
        this.readerButton(this.theme === 2 ? '日间' : '夜间', () => this.style(this.fontSize, this.theme === 2 ? 0 : 2))
      }.width('100%').padding({ left: 8, right: 8 }).backgroundColor('#252B2C')
    }.width('100%').height('100%').hitTestBehavior(HitTestMode.Transparent)
  }

  @Builder private readerSheet(preview: boolean) {
    Column() {
      Text(preview ? this.incomingPage?.layout.title ?? '' : this.chapterPages.title)
        .fontSize(11.5).fontColor(READER_HINT[this.theme]).maxLines(1)
        .width('100%').height(20).margin({ top: 36, bottom: 2 })
      Text(preview ? this.incomingPage?.layout.pages[this.incomingPage.page] ?? '' : this.chapterPages.pages[this.page])
        .fontSize(this.fontSize).fontColor(TEXT[this.theme])
        .lineHeight(this.lineHeight()).width('100%').fontFamily(READER_FONT)
        .textAlign(TextAlign.JUSTIFY).wordBreak(WordBreak.BREAK_ALL)
        .constraintSize({ maxHeight: Math.max(0, this.readerHeight - READER_TEXT_TOP - READER_FOOTER_HEIGHT) })
      Blank()
      Row() {
        Blank()
        if (this.tools) {
          Text(preview && this.incomingPage
            ? (this.incomingPage.page + 1) + ' / ' + this.incomingPage.layout.pages.length
            : (this.page + 1) + ' / ' + this.chapterPages.pages.length)
            .fontSize(11.5).fontColor(READER_HINT[this.theme])
        }
      }.height(READER_FOOTER_HEIGHT).alignItems(VerticalAlign.Top).padding({ top: 10 }).width('100%')
    }.width('100%').height('100%').padding({ left: READER_MARGIN, right: READER_MARGIN })
      .backgroundColor(PAPER[this.theme])
      .translate({ x: this.pageTranslation + (preview ? (this.incomingPage?.direction ?? 0) * this.readerWidth : 0) })
      .accessibilityLevel(preview ? 'no-hide-descendants' : 'auto')
  }

  @Builder private readerGestures() {
    Row() {
      Row() {
        Column().height('100%').layoutWeight(1).onClick(() => this.turn(-1))
        Column().height('100%').layoutWeight(2).onClick(() => {
          if (this.draggingPage || this.settlingPage) return
          this.tools = !this.tools
          this.panel = ''
        })
        Column().height('100%').layoutWeight(1).onClick(() => this.turn(1))
      }.layoutWeight(1).height('100%').gesture(
        PanGesture({ direction: PanDirection.Horizontal, distance: 8 })
          .onActionStart((event: GestureEvent) => {
            if (this.settlingPage || this.panel === 'contents') return
            this.draggingPage = true
            this.dragPage(event.offsetX)
          })
          .onActionUpdate((event: GestureEvent) => this.dragPage(event.offsetX))
          .onActionEnd((event: GestureEvent) => this.endDrag(event))
          .onActionCancel(() => {
            if (!this.draggingPage) return
            this.draggingPage = false
            this.settleTurn(false)
          })
      )
    }.width('100%').height('100%').padding({ left: this.backGestureLeft, right: this.backGestureRight })
      .hitTestBehavior(HitTestMode.None)
  }

  @Builder private reader() {
    Stack({ alignContent: Alignment.TopStart }) {
      Stack({ alignContent: Alignment.TopStart }) {
        this.readerSheet(false)
        if (this.incomingPage) {
          this.readerSheet(true)
        }
      }.width('100%').height('100%').clip(true).hitTestBehavior(HitTestMode.None)
      this.readerGestures()
      if (this.tools) {
        this.readerTools()
      }
      if (this.panel === 'contents') {
        Row() {
          Column() {
            Row() {
              Text('目录').fontSize(21).fontColor(INK).layoutWeight(1)
              this.action('关闭', () => { this.panel = '' })
            }.padding({ left: 16, right: 4 }).width('100%')
            List() {
              ForEach(this.content?.chapters ?? [], (item: ReaderChapter, index: number) => {
                ListItem() {
                  Text(item.title).fontSize(16).fontColor(index === this.chapter ? ACCENT : INK)
                    .width('100%').padding(16).onClick(() => this.pickChapter(index))
                }
              })
            }.divider({ strokeWidth: 1, color: '#EFEDE9' }).layoutWeight(1).width('100%')
          }.width('78%').height('100%').backgroundColor(Color.White)
          Column().layoutWeight(1).height('100%')
            .hitTestBehavior(HitTestMode.Block).accessibilityLevel('no')
            .onClick(() => { this.panel = '' })
        }.width('100%').height('100%')
      }
    }.width('100%').height('100%').backgroundColor(PAPER[this.theme])
      .onAreaChange((_, area: Area) => {
        const width = Number(area.width)
        const height = Number(area.height)
        if (width > 0 && height > 0 && (width !== this.readerWidth || height !== this.readerHeight)) {
          this.readerWidth = width
          this.readerHeight = height
          this.updateBackGestureMargins()
          this.restorePage(this.chapterPages.offsets[this.page])
        }
      })
  }

  build() {
    if (this.screen === ReaderScreen.Reader) {
      this.reader()
    } else {
      this.bookshelf()
    }
  }
}
