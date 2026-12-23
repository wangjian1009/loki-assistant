/** Rust 阅读会话提供展示快照。页面转发用户操作，保留网页导航和阅读排版。 */
import { webview } from '@kit.ArkWeb'
import { Rss as NativeRss, RssReader, RssReaderFailure, RssReaderSnapshot } from 'liblokiworkspace.so'
import { RssArticleScreen } from '../RssArticleScreen'
import { RssEntriesScreen } from '../RssEntriesScreen'
import { RssWebPage } from '../RssWebPage'

export interface RssHost {
  openRss(): Promise<NativeRss>
}

function failureText(failure: RssReaderFailure): string {
  switch (failure.operation) {
    case 'article': return '文章加载失败'
    case 'read': return '阅读状态标记失败'
    case 'batch': return '全部已读失败'
    case 'refresh': return '更新触发失败'
    default: return '条目加载失败'
  }
}

@Entry({ routeName: 'Rss' })
@Component
struct Rss {
  @State private view: RssReaderSnapshot | undefined = undefined
  @State private notice: string = ''
  @State private webUrl: string = ''
  @State private readerText: string = ''
  private webController: webview.WebviewController = new webview.WebviewController()
  private reader: RssReader | undefined = undefined
  private lifetime: number = 0

  aboutToAppear(): void {
    const host = this.getUIContext().getSharedLocalStorage()?.get<RssHost>('rssHost')
    if (!host) {
      this.notice = '缺少宿主注入，无法打开 RSS'
      return
    }
    const lifetime = ++this.lifetime
    host.openRss().then(rss => {
      if (lifetime !== this.lifetime) return
      this.reader = rss.openReader((view: RssReaderSnapshot) => {
        if (lifetime !== this.lifetime) return
        if (view.article?.id !== this.view?.article?.id) this.closeWeb()
        this.view = view
        this.notice = view.failure ? failureText(view.failure) : ''
      })
    }).catch(() => {
      if (lifetime === this.lifetime) this.notice = '工作区未就绪'
    })
  }

  aboutToDisappear(): void {
    this.lifetime++
    this.reader?.close()
    this.reader = undefined
  }

  private closeWeb(): void {
    this.readerText = ''
    this.webUrl = ''
  }

  onBackPress(): boolean {
    if (this.readerText) {
      this.readerText = ''
      return true
    }
    if (this.webUrl) {
      try {
        if (this.webController.accessBackward()) {
          this.webController.backward()
          return true
        }
      } catch (_) {
        // 网页尚未挂载时也可以立即返回正文。
      }
      this.closeWeb()
      return true
    }
    if (this.view?.article || this.view?.opening) {
      this.reader?.closeArticle()
      return true
    }
    return false
  }

  build() {
    Stack() {
      if (!this.view || this.view.opening) {
        LoadingProgress().width(32).height(32)
      } else if (this.view.article) {
        RssArticleScreen({
          entry: this.view.article,
          onBack: () => this.reader?.closeArticle(),
          onToggleRead: () => this.reader?.toggleRead(),
          onNext: () => this.reader?.nextUnread(),
          onTranslate: () => this.reader?.translate(),
          onOriginal: () => this.reader?.showOriginal(),
          onBilingual: () => this.reader?.showBilingual(),
          onAutomatic: (enabled: boolean) => this.reader?.setAutomaticTranslation(enabled),
          onOpenWeb: (address: string) => { this.webUrl = address }
        })
          .visibility(this.webUrl ? Visibility.Hidden : Visibility.Visible)
        if (this.webUrl) {
          RssWebPage({
            address: this.webUrl,
            controller: this.webController,
            readerText: this.$readerText,
            onClose: () => this.closeWeb()
          })
        }
      } else {
        RssEntriesScreen({
          unreadCount: this.view.unread_count,
          entries: this.view.entries,
          hasMore: this.view.has_more,
          updating: this.view.updating,
          pendingFeeds: this.view.pending_feeds,
          unreadOnly: this.view.unread_only,
          query: this.view.query,
          onMarkAllRead: () => this.reader?.markAllRead(),
          onSearch: (query: string) => this.reader?.search(query),
          onToggleUnread: () => this.reader?.toggleFilter(),
          onOpen: (id: string) => this.reader?.openArticle(id),
          onImage: async (id: string, icon: boolean): Promise<string> => (await this.reader?.image(id, icon)) ?? '',
          onReachEnd: () => this.reader?.loadMore(),
          onRefresh: () => this.reader?.refresh()
        })
      }

      if (this.notice.length > 0) {
        Text(this.notice)
          .fontSize(12)
          .fontColor('#FFFFFF')
          .backgroundColor('#666663')
          .borderRadius(16)
          .padding({ left: 14, right: 14, top: 8, bottom: 8 })
          .position({ x: '50%', y: '90%' })
          .translate({ x: '-50%' })
          .onClick(() => {
            this.notice = ''
            this.reader?.dismissFailure()
          })
      }
    }
    .width('100%')
    .height('100%')
  }
}
