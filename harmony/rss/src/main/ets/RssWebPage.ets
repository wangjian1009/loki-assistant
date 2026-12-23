import { webview } from '@kit.ArkWeb'
import { EXTRACT_ARTICLE_TEXT, readingBackground, readingText, webAddress } from './RssArticleContent'
import { RSS_BACKGROUND, RSS_DIVIDER, RSS_MUTED } from './RssTheme'
import { RssToolButton } from './RssToolButton'

/** 网页与 RSS 正文分开挂载，网页脚本只在临时浏览会话中运行。 */
@Component
export struct RssWebPage {
  @Require @Prop address: string = ''
  @Require controller: webview.WebviewController
  @Link readerText: string
  onClose: () => void = () => {}
  @State private host: string = ''
  @State private progress: number = 0
  @LocalStorageProp('rssFontSize') private bodySize: number = 16
  @LocalStorageProp('rssSpaced') private spaced: boolean = false
  @LocalStorageProp('rssDark') private dark: boolean = false
  private revision: number = 0

  aboutToDisappear(): void {
    this.revision++
  }

  private async toggleReader(): Promise<void> {
    if (this.readerText) {
      this.readerText = ''
      return
    }
    const revision = ++this.revision
    let content = ''
    try {
      const result = await this.controller.runJavaScriptExt(EXTRACT_ARTICLE_TEXT)
      content = result.getString().trim()
    } catch (_) {
      // 页面尚未就绪，保留原网页。
    }
    if (revision !== this.revision) {
      return
    }
    if (content) {
      this.readerText = content
    } else {
      try {
        this.getUIContext().getPromptAction().showToast({ message: '未能提取正文，请直接阅读网页' })
      } catch (_) {
        console.warn('无法显示正文提取提示')
      }
    }
  }

  build() {
    Column() {
      Row() {
        RssToolButton({ icon: $r('sys.symbol.chevron_left'), label: '返回 RSS 正文',
          action: () => this.onClose() })
        Text(this.host || webAddress(this.address)?.host || '')
          .fontSize(13)
          .fontColor(RSS_MUTED)
          .layoutWeight(1)
          .maxLines(1)
          .textOverflow({ overflow: TextOverflow.Ellipsis })
        RssToolButton({ icon: this.readerText ? $r('sys.symbol.compass') : $r('sys.symbol.book'),
          label: this.readerText ? '查看原网页' : '提取网页正文',
          action: () => { void this.toggleReader() } })
        if (!this.readerText) {
          RssToolButton({ icon: $r('sys.symbol.arrow_clockwise'), label: '刷新网页',
            action: () => this.controller.refresh() })
        }
      }
      .width('100%')
      .padding({ left: 10, right: 10, top: 6 })

      Progress({ value: this.progress, total: 100, type: ProgressType.Linear })
        .width('100%')
        .style({ strokeWidth: 2 })
        .backgroundColor(RSS_DIVIDER)
        .color(this.progress < 100 ? RSS_MUTED : RSS_DIVIDER)

      Stack() {
        Web({ src: this.address, controller: this.controller, incognitoMode: true })
          .width('100%')
          .height('100%')
          .javaScriptAccess(true)
          .domStorageAccess(true)
          .fileAccess(false)
          .multiWindowAccess(false)
          .onOverrideUrlLoading(request => request.isMainFrame() && !webAddress(request.getRequestUrl()))
          .onPageBegin(event => {
            this.revision++
            this.readerText = ''
            this.host = webAddress(event.url)?.host ?? ''
          })
          .onProgressChange(event => {
            this.progress = event.newProgress
          })
          .visibility(this.readerText ? Visibility.Hidden : Visibility.Visible)

        if (this.readerText) {
          Scroll() {
            Text(this.readerText)
              .fontColor(readingText(this.dark))
              .fontSize(this.bodySize)
              .lineHeight(this.bodySize * (this.spaced ? 1.85 : 1.6))
              .copyOption(CopyOptions.LocalDevice)
              .width('100%')
              .padding(20)
          }
          .align(Alignment.TopStart)
          .width('100%').height('100%').backgroundColor(readingBackground(this.dark))
        }
      }
      .width('100%').layoutWeight(1)
    }
    .width('100%')
    .height('100%')
    .backgroundColor(RSS_BACKGROUND)
  }
}
