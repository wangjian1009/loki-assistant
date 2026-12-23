/** 标题和正文整体滚动。RSS 内容禁用脚本，网页在单独的 Web 里加载。 */
import { webview } from '@kit.ArkWeb'
import { RssArticle } from 'liblokiworkspace.so'
import { formatFullDate } from './RssModel'
import { ARTICLE_ORIGIN, articleHtml, readingBackground, readingText, webAddress } from './RssArticleContent'
import { RSS_FAINT, RSS_MUTED, RSS_TITLE } from './RssTheme'
import { RssToolButton } from './RssToolButton'

@Component
export struct RssArticleScreen {
  @Watch('tryLoad') @Prop entry: RssArticle | undefined = undefined
  onBack: () => void = () => {}
  onToggleRead: () => void = () => {}
  onNext: () => void = () => {}
  onTranslate: () => void = () => {}
  onOriginal: () => void = () => {}
  onBilingual: () => void = () => {}
  onAutomatic: (enabled: boolean) => void = () => {}
  onOpenWeb: (address: string) => void = () => {}
  private loadedId: string | undefined = undefined
  private loadedRevision: number = -1
  private scroller: Scroller = new Scroller()
  private restoreOffset: number = 0
  private controller: webview.WebviewController = new webview.WebviewController()
  private attached: boolean = false
  @State private settings: boolean = false
  @LocalStorageLink('rssFontSize') @Watch('applyStyle') private bodySize: number = 16
  @LocalStorageLink('rssSpaced') @Watch('applyStyle') private spaced: boolean = false
  @LocalStorageLink('rssDark') @Watch('applyStyle') private dark: boolean = false

  private applyStyle(): void {
    this.loadedId = undefined
    this.tryLoad()
  }

  private tryLoad(): void {
    const revision = this.entry?.translation?.revision ?? 0
    if (!this.attached || !this.entry || (this.loadedId === this.entry.id && this.loadedRevision === revision)) {
      return
    }
    try {
      const html = articleHtml(this.entry, this.bodySize, this.spaced, this.dark)
      this.restoreOffset = this.loadedId === this.entry.id ? (this.scroller.currentOffset()?.yOffset ?? 0) : 0
      this.controller.loadData(html, 'text/html', 'UTF-8', ARTICLE_ORIGIN)
      // 自动已读回写只改变标签，保留正文与阅读位置。
      this.loadedId = this.entry.id
      this.loadedRevision = revision
    } catch (_) {
      this.toast('正文加载失败，可尝试查看网页原文')
    }
  }

  private showWebPage(value?: string): void {
    const address = webAddress(value)
    if (address) {
      this.onOpenWeb(address.href)
    } else {
      this.toast('没有可查看的网页链接')
    }
  }

  private toast(message: string): void {
    try {
      this.getUIContext().getPromptAction().showToast({ message: message })
    } catch (_) {
      console.warn('无法显示提示：' + message)
    }
  }

  private tint(): string {
    return this.dark ? '#C5C4BF' : RSS_MUTED
  }

  private requestTranslation(): void {
    if (this.entry?.translation?.consent) {
      this.onTranslate()
      return
    }
    const id = this.entry?.id
    this.getUIContext().showAlertDialog({
      title: '使用 AI 翻译',
      message: '文章标题和正文将通过当前电脑发送给已配置的 AI 供应商。译文会缓存在本机和电脑上。',
      primaryButton: { value: '取消', action: () => {} },
      secondaryButton: { value: '同意并翻译', action: () => {
        if (id === this.entry?.id) this.onTranslate()
      } }
    })
  }

  @Builder
  private translationMenu() {
    Menu() {
      MenuItem({ content: this.entry?.translation?.busy ? '停止翻译并查看原文' : '原文' })
        .selected(this.entry?.translation?.mode === 'original')
        .onClick(() => this.onOriginal())
      MenuItem({ content: '简体中文' })
        .selected(this.entry?.translation?.mode === 'chinese')
        .onClick(() => this.requestTranslation())
      MenuItem({ content: '双语对照' })
        .selected(this.entry?.translation?.mode === 'bilingual')
        .onClick(() => this.onBilingual())
      MenuItemGroup() {
        MenuItem({ content: '自动翻译此订阅' })
          .selected(this.entry?.translation?.automatic ?? false)
          .onClick(() => this.onAutomatic(!this.entry?.translation?.automatic))
      }
    }
  }

  @Builder
  private translationButton() {
    if (this.entry?.translation?.mode === 'original' && !this.entry?.translation?.automatic) {
      Button('翻译').height(44).width(54).fontSize(14).fontColor(this.tint())
        .padding(0).backgroundColor(Color.Transparent)
        .accessibilityText('翻译成简体中文')
        .onClick(() => this.requestTranslation())
    } else {
      Button({ type: ButtonType.Normal }) {
        Row({ space: 3 }) {
          Text(this.entry?.translation?.mode === 'bilingual' ? '双语' :
            (this.entry?.translation?.mode === 'original' ? '翻译' : '中文'))
            .fontSize(14).fontColor(this.dark ? '#B6D8C7' : '#396153')
          SymbolGlyph($r('sys.symbol.chevron_down')).fontSize(11)
            .fontColor([this.dark ? '#B6D8C7' : '#396153'])
        }
        .padding({ left: 10, right: 10 }).height(32).borderRadius(16)
        .backgroundColor(this.dark ? '#33463D' : '#E4ECE6')
      }.height(44).padding(0).backgroundColor(Color.Transparent)
        .accessibilityText('翻译显示与订阅设置')
        .bindMenu(this.translationMenu(), { placement: Placement.BottomRight })
    }
  }

  @Builder
  private header() {
    Column({ space: 8 }) {
      Text(this.entry ? formatFullDate(this.entry.date) : '')
        .fontSize(12).fontColor(this.dark ? this.tint() : RSS_FAINT)
      Text(this.entry?.translation?.title || this.entry?.title || '无标题')
        .fontSize(29).lineHeight(35).fontWeight(FontWeight.Bold)
        .fontColor(this.dark ? readingText(true) : RSS_TITLE)
        .accessibilityDescription('点击在应用内查看网页原文')
        .onClick(() => this.showWebPage(this.entry?.link))
      if (this.entry?.translation?.mode === 'bilingual' && this.entry?.translation?.title &&
        this.entry?.translation?.title !== this.entry?.title) {
        Text(this.entry?.title ?? '').fontSize(15).lineHeight(21).fontColor(this.tint())
      }
      Text((this.entry?.feed_title || '').toUpperCase() +
        (this.entry?.translation?.busy ? `    ·    翻译中 ${this.entry.translation.completed}/${this.entry.translation.total}` :
          (this.entry?.translation?.html !== undefined ? '    ·    AI 翻译' : '')))
        .fontSize(11).fontColor(this.dark ? this.tint() : RSS_FAINT)
        .letterSpacing(0.5).maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
      if (this.entry?.translation?.error) {
        Row({ space: 8 }) {
          Text(this.entry.translation.error).fontSize(13).fontColor(this.tint()).layoutWeight(1)
          Text('重新翻译').fontSize(14).fontWeight(FontWeight.Medium)
            .fontColor(this.dark ? '#B6D8C7' : '#396153').padding(8)
            .onClick(() => this.requestTranslation())
        }.width('100%')
      }
    }
    .width('100%').alignItems(HorizontalAlign.Start)
    .padding({ left: 20, right: 20, top: 32, bottom: 34 })
  }

  @Builder
  private readingSettings() {
    Row() {
      RssToolButton({ icon: $r('sys.symbol.minus'), label: '缩小字号', tint: this.tint(),
        action: () => { this.bodySize = Math.max(14, this.bodySize - 1) } })
        .enabled(this.bodySize > 14)
      Text(`${this.bodySize}`).fontSize(15).fontColor(this.tint())
      RssToolButton({ icon: $r('sys.symbol.plus'), label: '放大字号', tint: this.tint(),
        action: () => { this.bodySize = Math.min(24, this.bodySize + 1) } })
        .enabled(this.bodySize < 24)
      Text(this.spaced ? '宽松行距' : '标准行距')
        .fontSize(14).fontColor(this.tint()).padding(10)
        .onClick(() => { this.spaced = !this.spaced })
      Text(this.dark ? '切换浅色' : '切换深色')
        .fontSize(14).fontColor(this.tint()).padding(10)
        .onClick(() => { this.dark = !this.dark })
    }
    .width('100%').justifyContent(FlexAlign.SpaceAround).padding({ left: 8, right: 8 })
  }

  build() {
    Column() {
      Row() {
        RssToolButton({ icon: $r('sys.symbol.xmark'), label: '返回列表', tint: this.tint(),
          action: () => this.onBack() })
        Blank()
        if (this.entry?.translation && (this.entry.translation.available || this.entry.translation.automatic ||
          this.entry.translation.mode !== 'original' || this.settings)) {
          this.translationButton()
        }
        if (webAddress(this.entry?.link)) {
          RssToolButton({ icon: $r('sys.symbol.compass'), label: '查看网页原文', tint: this.tint(),
            action: () => this.showWebPage(this.entry?.link) })
        }
      }
      .width('100%').padding({ left: 10, right: 10, top: 6 })

      Scroll(this.scroller) {
        Column() {
          this.header()
          Web({ src: '', controller: this.controller })
            .width('100%')
            .layoutMode(WebLayoutMode.FIT_CONTENT)
            .javaScriptAccess(false)
            .domStorageAccess(false)
            .fileAccess(false)
            .zoomAccess(false)
            .multiWindowAccess(false)
            .backgroundColor(Color.Transparent)
            .onControllerAttached(() => {
              this.attached = true
              this.tryLoad()
            })
            .onPageEnd(() => {
              if (this.restoreOffset > 0) {
                this.scroller.scrollTo({ xOffset: 0, yOffset: this.restoreOffset, animation: false })
                this.restoreOffset = 0
              }
            })
            .onLoadIntercept(event => {
              const request = event?.data
              if (!request?.isMainFrame()) {
                return false
              }
              const address = request.getRequestUrl()
              if (request.isRequestGesture()) {
                this.showWebPage(address)
                return true
              }
              // 阻止订阅内容自动重定向阅读页。
              return address !== 'about:blank' && address !== ARTICLE_ORIGIN &&
                !address.startsWith('data:text/html')
            })
        }.width('100%')
      }
      .layoutWeight(1)
      .align(Alignment.TopStart)
      .scrollBar(BarState.Off)

      if (this.settings) {
        this.readingSettings()
      }
      Row() {
        RssToolButton({ icon: this.entry?.unread ? $r('sys.symbol.circle_fill') : $r('sys.symbol.circle'),
          label: this.entry?.unread ? '标为已读' : '标为未读',
          iconSize: 15, tint: this.tint(), action: () => this.onToggleRead() })
        RssToolButton({ icon: $r('sys.symbol.chevron_down'), label: '下一篇未读', tint: this.tint(),
          action: () => this.onNext() })
        RssToolButton({ icon: $r('sys.symbol.textformat'), label: '阅读设置',
          tint: this.settings ? readingText(this.dark) : this.tint(), action: () => { this.settings = !this.settings } })
      }
      .width('100%').height(54).padding({ left: 10, right: 10 })
      .justifyContent(FlexAlign.SpaceBetween)
    }
    .width('100%').height('100%')
    .backgroundColor(readingBackground(this.dark))
  }
}
