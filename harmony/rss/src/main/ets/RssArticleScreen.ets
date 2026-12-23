/**
 * 阅读屏：Reeder 式极简 chrome + Web 正文，正文为不可信 HTML，
 * 关闭 JS/存储/文件访问，主帧手势外链交系统浏览器。
 */
import { common } from '@kit.AbilityKit'
import { webview } from '@kit.ArkWeb'
import { RssEntry } from 'liblokiworkspace.so'
import { formatFullDate } from './RssModel'
import { RSS_BACKGROUND, RSS_FAINT, RSS_MUTED, RSS_PLACEHOLDER, RSS_TEXT, RSS_TITLE } from './RssTheme'

const ARTICLE_STYLE =
  '<style>body{margin:0;padding:22px 26px 40px;font:16px/27px -apple-system,"PingFang SC",sans-serif;' +
  'color:#555552;background:#EFEEE9;word-wrap:break-word}' +
  'img{max-width:100%;height:auto;border-radius:6px}' +
  'a{color:#555552;font-weight:600;text-decoration:underline}' +
  'blockquote{margin:12px 0;padding-left:14px;border-left:3px solid #D8D5CE;color:#8B8B87}' +
  'pre{white-space:pre-wrap;font-size:14px}</style>'

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
}

function articleHtml(entry: RssEntry): string {
  const body = entry.content ?? ''
  const inner = entry.content_type === 'text/plain'
    ? `<pre>${escapeHtml(body)}</pre>`
    : body
  return `<!doctype html><html><head><meta charset="utf-8">` +
    `<meta name="viewport" content="width=device-width,initial-scale=1">` +
    `${ARTICLE_STYLE}</head><body>${inner}</body></html>`
}

@Component
export struct RssArticleScreen {
  @Watch('onEntryChange') @Prop entry: RssEntry | undefined = undefined
  onBack: () => void = () => {}
  onToggleRead: () => void = () => {}
  onNext: () => void = () => {}
  private controller: webview.WebviewController = new webview.WebviewController()
  @State private attached: boolean = false

  private unread(): boolean {
    return (this.entry?.tags ?? []).includes('unread')
  }

  /** 详情异步到达或切换下一篇时重载正文；onAppear 只触发一次，覆盖不了异步赋值。 */
  private onEntryChange(): void {
    this.tryLoad()
  }

  /** controller 挂载前 loadData 无效，与 OrgRenderer 一致等 onControllerAttached 后再载。 */
  private tryLoad(): void {
    if (!this.attached || !this.entry) {
      return
    }
    this.controller.loadData(articleHtml(this.entry), 'text/html', 'UTF-8', 'https://localhost/')
  }

  private openLink(url: string): void {
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext
      context.openLink(url, { appLinkingOnly: false }).catch(() => {
        this.toast('无法打开网页链接')
      })
    } catch (_) {
      this.toast('无法打开网页链接')
    }
  }

  private toast(message: string): void {
    try {
      this.getUIContext().getPromptAction().showToast({ message: message })
    } catch (_) {
      console.warn('无法显示提示：' + message)
    }
  }

  build() {
    Column() {
      Row() {
        Text('✕')
          .fontSize(18)
          .fontColor(RSS_TEXT)
          .onClick(() => this.onBack())
        Blank()
        Circle({ width: 11, height: 11 })
          .fill(this.unread() ? RSS_TEXT : RSS_PLACEHOLDER)
          .onClick(() => this.onToggleRead())
        Text('≡')
          .fontSize(19)
          .fontColor(RSS_MUTED)
          .margin({ left: 24 })
          .onClick(() => {
            const link = this.entry?.link
            if (link) {
              this.openLink(link)
            }
          })
      }
      .width('100%')
      .padding({ left: 22, right: 22, top: 16 })

      Column() {
        Text(this.entry ? formatFullDate(this.entry.date) : '')
          .fontSize(11)
          .fontColor(RSS_FAINT)
          .letterSpacing(1)
        Text(this.entry?.title ?? '')
          .fontSize(29)
          .fontWeight(FontWeight.Bold)
          .fontColor(RSS_TITLE)
          .lineHeight(37)
          .margin({ top: 12 })
        Text((this.entry?.feed_title ?? this.entry?.feed_id ?? '').toUpperCase())
          .fontSize(11)
          .fontColor(RSS_FAINT)
          .letterSpacing(1)
          .margin({ top: 10 })
      }
      .width('100%')
      .alignItems(HorizontalAlign.Start)
      .padding({ left: 26, right: 26, top: 26 })

      Scroll() {
        Web({ src: '', controller: this.controller })
          .width('100%')
          .layoutMode(WebLayoutMode.FIT_CONTENT)
          .javaScriptAccess(false)
          .domStorageAccess(false)
          .fileAccess(false)
          .zoomAccess(false)
          .backgroundColor(Color.Transparent)
          .onControllerAttached(() => {
            this.attached = true
            this.tryLoad()
          })
          .onLoadIntercept(event => {
            const request = event?.data
            if (!request) {
              return false
            }
            const url = request.getRequestUrl()
            // 只拦主帧手势外链交系统浏览器；其余（含主文档与正文子资源）一律放行。
            if (request.isMainFrame() && request.isRequestGesture() && /^https?:\/\//i.test(url)) {
              this.openLink(url)
              return true
            }
            return false
          })
      }
      .layoutWeight(1)
      .scrollBar(BarState.Off)
      .backgroundColor(RSS_BACKGROUND)

      Row() {
        Circle({ width: 11, height: 11 })
          .fill(RSS_TEXT)
          .onClick(() => this.onToggleRead())
        Text('⌄')
          .fontSize(22)
          .fontColor(RSS_MUTED)
          .onClick(() => this.onNext())
        Text('⇥')
          .fontSize(19)
          .fontColor(RSS_MUTED)
          .onClick(() => {
            const link = this.entry?.link
            if (link) {
              this.openLink(link)
            }
          })
      }
      .width('100%')
      .height(62)
      .justifyContent(FlexAlign.SpaceAround)
      .alignItems(VerticalAlign.Center)
    }
    .width('100%')
    .height('100%')
    .backgroundColor(RSS_BACKGROUND)
  }
}
