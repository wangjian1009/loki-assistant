import { webview } from '@kit.ArkWeb'
import { fileIo } from '@kit.CoreFileKit'
import { ApplicationStateChangeCallback, common } from '@kit.AbilityKit'

const ATTACHMENT_PREFIX: string = 'https://loki-attachment.invalid/'
const OPEN_ATTACHMENT_PREFIX: string = ATTACHMENT_PREFIX + 'open/'

export type AttachmentOpenIssue = 'failed' | 'unsupported'
export type OpenAttachment = (source: string, onDownload: () => void) => Promise<AttachmentOpenIssue | undefined> | null

const STYLES: string = `
  :root { color-scheme: dark; }
  html, body { margin: 0; padding: 0; background: transparent; }
  body { color: #f1f3fa; font: 15px/1.58 sans-serif; overflow-wrap: anywhere; }
  p, ul, ol, blockquote, pre, table, dl { margin: 0 0 .75em; }
  h1, h2, h3, h4, h5, h6 { margin: .8em 0 .35em; line-height: 1.35; font-weight: 650; }
  h1 { font-size: 1.5em; } h2 { font-size: 1.32em; } h3 { font-size: 1.18em; }
  h4, h5, h6 { font-size: 1.05em; }
  body > :first-child, main > :first-child, section > :first-child { margin-top: 0; }
  body > :last-child, main > :last-child, section > :last-child { margin-bottom: 0; }
  ul, ol { padding-inline-start: 1.4em; }
  li > p { margin: 0; } li > ul, li > ol { margin: .2em 0; }
  blockquote { border-left: 3px solid #57668f; padding-left: 10px; color: #c6d0e4; }
  code, pre { font-family: monospace; font-size: .92em; }
  code { background: #282f42; color: #d3dcff; border-radius: 4px; padding: 1px 4px; }
  pre { margin-block: .55em .75em; padding: 10px 12px; border: 1px solid #303744;
    border-radius: 9px; background: #121720; color: #d5ece1; white-space: pre-wrap;
    overflow-wrap: anywhere; tab-size: 4; }
  pre code { font-size: inherit; padding: 0; background: transparent; color: inherit; }
  table { border-collapse: collapse; width: 100%; font-size: .94em; }
  td, th { border: 1px solid #41495b; padding: 5px 7px; text-align: start; }
  th, thead { background: #282f42; font-weight: 650; }
  a { color: #c2ccff; }
  img { max-width: 100%; height: auto; display: block; margin-block: .5em; border-radius: 8px; }
  hr { border: 0; border-top: 1px solid #41495b; }
  .detail { color: #a8b1c4; font-size: 13px; }
  .detail h1, .detail h2, .detail h3 { font-size: 1.12em; }
  .detail pre { background: #171b23; color: #a8b1c4; }
  .attachment-download { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 8px;
    margin-block: 4px; font-size: 12px; color: #a8b1c4; }
  .attachment-track { display: block; flex-basis: 120px; height: 3px; border-radius: 2px;
    background: #303744; overflow: hidden; }
  .attachment-track::before { content: ''; display: block; width: 32px; height: 100%; border-radius: inherit;
    background: #c2ccff; animation: attachment-progress 1.2s linear infinite; }
  @keyframes attachment-progress { from { transform: translateX(-32px); } to { transform: translateX(120px); } }
  .attachment-error { color: #ffb4b1; }
  .attachment-retry { display: inline-flex; align-items: center; min-height: 32px; padding-inline: 10px;
    border-radius: 6px; background: #1b1f28; text-decoration: none; }
`

function renderAttachmentLinks(content: string, activeLink: string, issue?: AttachmentOpenIssue): string {
  let index = 0
  // 本地附件地址由解析器输出，路径中的每个字节均已编码。
  return content.replace(/<a(\s[^>]*)>((?:(?!<a\s)[\s\S])*?)<\/a>/g,
    (link: string, attributes: string, label: string): string => {
      const href = attributes.match(/\shref="(https:\/\/loki-attachment\.invalid\/open\/(?:%[\dA-F]{2})+)"/)
      if (!href) return link
      const target = `${href[1]}?link=${index++}`
      const anchor = `<a${attributes.replace(href[0], ` href="${target}"`)}>${label}</a>`
      // ArkWeb 会将 URL 中的某些转义还原，例如 %2E。
      if (!activeLink || decodeURIComponent(target) !== activeLink) return anchor
      if (!issue) {
        return anchor + '<span class="attachment-download" role="status">正在下载附件' +
          '<span class="attachment-track" aria-hidden="true"></span></span>'
      }
      const message = issue === 'unsupported' ? '此手机不支持预览该文件格式' : '无法下载或读取附件'
      const retry = issue === 'failed' ? `<a class="attachment-retry" href="${target}">重试</a>` : ''
      return anchor + `<span class="attachment-download"><span class="attachment-error" role="status">${message}</span>` +
        retry + '</span>'
    })
}

@Component
export struct OrgRenderer {
  @Prop @Watch('loadContent') source: string = ''
  @Prop @Watch('loadContent') format: string = 'auto'
  @Prop @Watch('loadContent') subdued: boolean = false
  @Prop zoomEnabled: boolean = true
  parse: (source: string, format: string) => string = () => ''
  readImage: (source: string) => Promise<string> = () => Promise.reject(new Error('图片不可用'))
  onOpenAttachment?: OpenAttachment
  onOpenWebLink?: (url: string) => void
  onContentReady: () => void = () => {}
  @State private failed: boolean = false
  private readonly controller: webview.WebviewController = new webview.WebviewController()
  private attached: boolean = false
  private laidOut: boolean = false
  private pendingLoad: boolean = false
  // 系统文本选择菜单打开期间整页重载会清空选区，拷贝等菜单项随之消失，选区存在时挂起加载。
  private selecting: boolean = false
  // 页面隐藏或应用退后台时布局宽度仍在，但 Web 没有有效绘制表面，此时加载会得到错误的 viewport 与缩放。
  private offScreen: boolean = false
  private backgrounded: boolean = false
  private repairLoad: boolean = false
  private appContext?: common.ApplicationContext
  private appStateCallback?: ApplicationStateChangeCallback
  private activeLink: string = ''
  private attachmentIssue?: AttachmentOpenIssue

  aboutToAppear(): void {
    const context = this.getUIContext().getHostContext()
    if (!context) return
    this.appContext = context.getApplicationContext()
    this.appStateCallback = {
      onApplicationForeground: () => {
        this.backgrounded = false
        this.resumeLoad()
      },
      onApplicationBackground: () => { this.backgrounded = true }
    }
    this.appContext.on('applicationStateChange', this.appStateCallback)
  }

  aboutToDisappear(): void {
    this.attached = false
    if (this.appContext && this.appStateCallback) this.appContext.off('applicationStateChange', this.appStateCallback)
  }

  private openAttachment(url: string): void {
    const source = decodeURIComponent(url.substring(OPEN_ATTACHMENT_PREFIX.length).split('?')[0])
    const link = decodeURIComponent(url)
    const request = this.onOpenAttachment?.(source, () => {
      this.activeLink = link
      this.attachmentIssue = undefined
      // 等待导航拦截返回后再更新正文。
      setTimeout(() => { if (this.activeLink === link && !this.attachmentIssue) this.loadContent() }, 0)
    })
    if (!request) return
    void request.then(issue => {
      if (!issue && this.activeLink !== link) return
      this.activeLink = issue ? link : ''
      this.attachmentIssue = issue
      this.loadContent()
    })
  }

  private interceptImage(url: string): WebResourceResponse | null {
    const prefix = ATTACHMENT_PREFIX + 'inline/'
    if (!url.startsWith(prefix)) return null
    const response = new WebResourceResponse()
    response.setResponseIsReady(false)
    try {
      const source = decodeURIComponent(url.substring(prefix.length))
      this.readImage(source).then(path => {
        const file = fileIo.openSync(path, fileIo.OpenMode.READ_ONLY)
        try {
          const data = new ArrayBuffer(fileIo.statSync(path).size)
          fileIo.readSync(file.fd, data)
          const extension = path.substring(path.lastIndexOf('.') + 1)
          response.setResponseMimeType('image/' + (extension === 'jpg' ? 'jpeg' : extension))
          response.setResponseCode(200)
          response.setResponseData(data)
        } finally {
          fileIo.closeSync(file)
        }
        response.setResponseIsReady(true)
      }).catch(() => {
        response.setResponseCode(404)
        response.setResponseData('')
        response.setResponseIsReady(true)
      })
    } catch (_) {
      response.setResponseCode(404)
      response.setResponseData('')
      response.setResponseIsReady(true)
    }
    return response
  }

  private notVisible(): boolean {
    return this.offScreen || this.backgrounded
  }

  private resumeLoad(): void {
    if (this.pendingLoad || this.repairLoad) this.loadContent()
  }

  private loadContent(): void {
    if (!this.attached) return
    if (!this.laidOut || this.notVisible() || this.selecting) {
      // 组件还没有宽度，或不在可见状态（页面隐藏、应用退后台）。此时加载会按错误宽度计算 viewport，恢复显示后页面缩放异常。
      this.pendingLoad = true
      return
    }
    try {
      const content = this.parse(this.source, this.format)
      if (!content && this.source) {
        this.failed = true
        return
      }
      this.controller.loadData(
        '<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">' +
        '<style>' + STYLES + '</style></head><body' + (this.subdued ? ' class="detail"' : '') +
        '>' + (this.onOpenAttachment ? renderAttachmentLinks(content, this.activeLink, this.attachmentIssue) : content) +
        '</body></html>',
        'text/html', 'UTF-8', 'https://localhost/')
      this.pendingLoad = false
      this.repairLoad = false
    } catch (_) {
      this.failed = true
    }
  }

  build() {
    if (this.failed) {
      Text(this.source).width('100%').fontSize(15).lineHeight(24)
        .fontColor('#F1F3FA').copyOption(CopyOptions.LocalDevice)
    } else {
      Web({ src: '', controller: this.controller })
        .width('100%').backgroundColor(Color.Transparent).layoutMode(WebLayoutMode.FIT_CONTENT)
        .zoomAccess(this.zoomEnabled)
        .javaScriptAccess(false).domStorageAccess(false).fileAccess(false).blockNetwork(true)
        .onInterceptRequest(event => this.interceptImage(event?.request.getRequestUrl() ?? '') as WebResourceResponse)
        .onLoadIntercept(event => {
          const request = event?.data
          if (!request) return true
          const url = request.getRequestUrl()
          if (url.startsWith(OPEN_ATTACHMENT_PREFIX)) {
            try { this.openAttachment(url) } catch (_) {}
            return true
          }
          if (request.isMainFrame() && request.isRequestGesture() && /^https?:\/\//i.test(url) &&
            !url.startsWith(ATTACHMENT_PREFIX)) {
            this.onOpenWebLink?.(url)
            return true
          }
          return url !== 'about:blank' && url !== 'https://localhost/' && !url.startsWith('data:text/html')
        })
        .onPageEnd(() => {
          // 加载完成时已不可见（例如加载刚开始就退后台）则缩放可能已错，恢复可见后重载一次自愈。
          if (this.notVisible()) this.repairLoad = true
          this.onContentReady()
        })
        .onTextSelectionChange((text: string) => {
          this.selecting = text.length > 0
          if (!this.selecting) this.resumeLoad()
        })
        .onControllerAttached(() => {
          this.attached = true
          this.loadContent()
        })
        .onAreaChange((_oldValue: Area, newValue: Area) => {
          const laidOut = Number(newValue.width) > 0
          if (laidOut === this.laidOut) return
          this.laidOut = laidOut
          if (laidOut) this.resumeLoad()
        })
        .onVisibleAreaChange([0.0, 1.0], (_isVisible: boolean, ratio: number) => {
          const offScreen = ratio <= 0
          if (offScreen === this.offScreen) return
          this.offScreen = offScreen
          if (!offScreen) this.resumeLoad()
        })
    }
  }
}
