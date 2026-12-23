/**
 * RSS 阅读根页面：未读列表与阅读页两屏。
 *
 * 启动直达 Unread 列表，不提供订阅选择与目录切换；页面只消费 Rust 句柄
 * 给出的数据与订阅，请求、分页、打标、更新触发与状态投影全部在
 * library/service-proxy 的 rss 模块完成，本文件不做业务计算。
 */
import {
  Rss as NativeRss, RssEntry, RssEntryQuery, RssEntrySummary, RssEntryFilter, RssResult,
  RssStatus, RssStatusChanged, RssReadBatch, StatusSubscription
} from 'liblokiworkspace.so'
import { RssArticleScreen } from '../RssArticleScreen'
import { RssEntriesScreen } from '../RssEntriesScreen'
import { isUnread } from '../RssModel'

/** entry 的 Ability 注入宿主：提供 Rust 句柄与当前电脑标识 */
export interface RssHost {
  openRss(): Promise<NativeRss>
  selectedEndpointId(): string
}

function okOf<T>(result: RssResult<T>): T | undefined {
  return result.kind === 'ok' ? result.data : undefined
}

interface RssFilter {
  unreadOnly: boolean
  query: string
}

const DEFAULT_FILTER: RssFilter = { unreadOnly: true, query: '' }

@Entry({ routeName: 'Rss' })
@Component
struct Rss {
  @State private showArticle: boolean = false
  @State private status: RssStatus | undefined = undefined
  @State private entries: RssEntrySummary[] = []
  @State private hasMore: boolean = false
  @State private article: RssEntry | undefined = undefined
  @State private notice: string = ''
  @State private filter: RssFilter = DEFAULT_FILTER
  private rss: NativeRss | undefined = undefined
  private endpoint: string = ''
  private subscription: StatusSubscription | undefined = undefined
  private nextCursor: string | undefined = undefined
  private loadingMore: boolean = false
  private revision: number = 0
  private wasUpdating: boolean = false

  aboutToAppear(): void {
    const host = this.getUIContext().getSharedLocalStorage()?.get<RssHost>('rssHost')
    if (!host) {
      this.notice = '缺少宿主注入，无法打开 RSS'
      return
    }
    this.endpoint = host.selectedEndpointId()
    host.openRss().then(rss => {
      this.rss = rss
      this.subscription = rss.watchStatus((changed: RssStatusChanged) => {
        this.applyStatus(changed)
      })
      this.loadEntries(true)
    }).catch(() => {
      this.notice = '工作区未就绪'
    })
  }

  aboutToDisappear(): void {
    this.subscription?.cancel()
    this.subscription = undefined
  }

  private applyStatus(changed: RssStatusChanged): void {
    this.status = changed.status
    // 选中态可能滞后于实际绑定；状态首帧携带真实 endpoint，兜底补拉列表。
    if (this.endpoint.length === 0 && changed.endpoint_id) {
      this.endpoint = changed.endpoint_id
      this.loadEntries(true)
    }
    const updating = changed.status?.update?.updating ?? false
    if (this.wasUpdating && !updating) {
      this.loadEntries(true)
    }
    this.wasUpdating = updating
  }

  private query(): RssEntryQuery {
    const query: RssEntryQuery = { limit: 50, include: ['summary', 'thumbnail'] }
    if (this.filter.unreadOnly) {
      query.unread = true
    }
    if (this.filter.query.length > 0) {
      query.q = this.filter.query
    }
    return query
  }

  private loadEntries(reset: boolean): void {
    const rss = this.rss
    if (!rss || this.endpoint.length === 0) {
      return
    }
    if (reset) {
      this.nextCursor = undefined
      this.entries = []
    } else if (!this.hasMore || this.loadingMore) {
      return
    }
    this.loadingMore = true
    const revision = ++this.revision
    const query = this.query()
    query.cursor = this.nextCursor
    rss.entries(this.endpoint, query).then(result => {
      this.loadingMore = false
      if (revision !== this.revision) {
        return
      }
      const data = okOf(result)
      if (!data) {
        this.notice = '条目加载失败'
        return
      }
      this.entries = reset ? data.entries : this.entries.concat(data.entries)
      this.hasMore = data.has_more
      this.nextCursor = data.next_cursor
    })
  }

  private openArticle(entry: RssEntrySummary): void {
    const rss = this.rss
    if (!rss) {
      return
    }
    this.showArticle = true
    rss.entry(this.endpoint, entry.id).then(result => {
      const data = okOf(result)
      this.article = data
      if (data && isUnread(data)) {
        this.setRead(entry.id, true)
      }
    })
  }

  private setRead(id: string, read: boolean): void {
    this.rss?.setRead(this.endpoint, id, read).then(result => {
      if (result.kind !== 'ok') {
        this.notice = '阅读状态标记失败'
        return
      }
      if (read) {
        this.entries = this.entries.filter(entry => entry.id !== id)
      } else {
        this.loadEntries(true)
      }
      if (this.article && this.article.id === id) {
        const tags = read
          ? this.article.tags.filter(tag => tag !== 'unread')
          : this.article.tags.concat(['unread'])
        this.article = {
          id: this.article.id, title: this.article.title, link: this.article.link,
          date: this.article.date, feed_id: this.article.feed_id,
          feed_title: this.article.feed_title, tags: tags,
          has_enclosures: this.article.has_enclosures, summary: this.article.summary,
          thumbnail: this.article.thumbnail, content_type: this.article.content_type,
          content: this.article.content, enclosures: this.article.enclosures
        }
      }
    })
  }

  private markAllRead(): void {
    const filter: RssEntryFilter = { unread: true }
    const request: RssReadBatch = {
      filter: filter,
      read: true
    }
    this.rss?.markRead(this.endpoint, request).then(result => {
      if (result.kind === 'ok') {
        this.loadEntries(true)
      } else {
        this.notice = '全部已读失败'
      }
    })
  }

  private refresh(): void {
    try {
      this.rss?.startUpdate(this.endpoint, undefined)
    } catch (_) {
      this.notice = '更新触发失败'
    }
  }

  private nextUnread(): void {
    const current = this.article?.id
    const next = this.entries.find(entry => entry.id !== current && isUnread(entry))
    if (next) {
      this.openArticle(next)
    } else {
      this.showArticle = false
    }
  }

  build() {
    Stack() {
      if (this.showArticle) {
        RssArticleScreen({
          entry: this.article,
          onBack: () => {
            this.showArticle = false
          },
          onToggleRead: () => {
            const article = this.article
            if (article) {
              this.setRead(article.id, !isUnread(article))
            }
          },
          onNext: () => this.nextUnread()
        })
      } else {
        RssEntriesScreen({
          unreadCount: this.status?.unread_count,
          entries: this.entries,
          hasMore: this.hasMore,
          updating: this.status?.update?.updating ?? false,
          pendingFeeds: this.status?.update?.pending_feeds ?? 0,
          unreadOnly: this.filter.unreadOnly,
          onMarkAllRead: () => this.markAllRead(),
          onSearch: (query: string) => {
            this.filter = { unreadOnly: this.filter.unreadOnly, query: query }
            this.loadEntries(true)
          },
          onToggleUnread: () => {
            this.filter = { unreadOnly: !this.filter.unreadOnly, query: this.filter.query }
            this.loadEntries(true)
          },
          onOpen: (entry: RssEntrySummary) => this.openArticle(entry),
          onReachEnd: () => this.loadEntries(false),
          onRefresh: () => this.refresh()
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
          })
      }
    }
    .width('100%')
    .height('100%')
  }
}
