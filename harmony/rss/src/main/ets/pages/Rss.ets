/**
 * RSS 阅读根页面：三屏切换与数据编排。
 *
 * 页面只消费 Rust 句柄给出的数据与订阅：请求、分页、打标、更新触发与
 * 状态投影全部在 library/service-proxy 的 rss 模块完成，本文件不做业务计算。
 */
import {
  Rss as NativeRss, RssEntry, RssEntryFilter, RssEntryQuery, RssEntrySummary, RssFeed,
  RssResult, RssStatus, RssStatusChanged, RssTagRequest, RssUpdateActivity, StatusSubscription
} from 'liblokiworkspace.so'
import { RssArticleScreen } from '../RssArticleScreen'
import { RssEntriesScreen } from '../RssEntriesScreen'
import { RssFeedsScreen } from '../RssFeedsScreen'
import { isStarred, isUnread } from '../RssModel'

/** entry 的 Ability 注入宿主：提供 Rust 句柄与当前电脑标识 */
export interface RssHost {
  openRss(): Promise<NativeRss>
  selectedEndpointId(): string
}

interface RssFilter {
  feedId: string
  title: string
  unreadOnly: boolean
  starredOnly: boolean
  query: string
}

const DEFAULT_FILTER: RssFilter = {
  feedId: '', title: 'Unread', unreadOnly: true, starredOnly: false, query: ''
}

function okOf<T>(result: RssResult<T>): T | undefined {
  return result.kind === 'ok' ? result.data : undefined
}

@Entry({ routeName: 'Rss' })
@Component
struct Rss {
  @State private screen: number = 0
  @State private feeds: RssFeed[] = []
  @State private status: RssStatus | undefined = undefined
  @State private activity: RssUpdateActivity | undefined = undefined
  @State private filter: RssFilter = DEFAULT_FILTER
  @State private entries: RssEntrySummary[] = []
  @State private hasMore: boolean = false
  @State private article: RssEntry | undefined = undefined
  @State private notice: string = ''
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
      this.loadFeeds()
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
    this.activity = changed.activity
    const updating = changed.status?.update?.updating ?? false
    if (this.wasUpdating && !updating) {
      this.loadFeeds()
      this.loadEntries(true)
    }
    this.wasUpdating = updating
  }

  private query(): RssEntryQuery {
    const query: RssEntryQuery = { limit: 50, include: ['summary', 'thumbnail'] }
    if (this.filter.feedId.length > 0) {
      query.feed_id = this.filter.feedId
    }
    if (this.filter.starredOnly) {
      query.tag = ['starred']
    }
    if (this.filter.unreadOnly) {
      query.unread = true
    }
    if (this.filter.query.length > 0) {
      query.q = this.filter.query
    }
    return query
  }

  private loadFeeds(): void {
    const rss = this.rss
    if (!rss || this.endpoint.length === 0) {
      return
    }
    const revision = ++this.revision
    rss.feeds(this.endpoint).then(result => {
      if (revision !== this.revision) {
        return
      }
      const data = okOf(result)
      if (data) {
        this.feeds = data.feeds
      } else {
        this.notice = '订阅列表加载失败'
      }
    })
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
    this.screen = 2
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
      this.entries = this.entries.map(entry => {
        if (entry.id !== id) {
          return entry
        }
        const updated: RssEntrySummary = {
          id: entry.id, title: entry.title, link: entry.link, date: entry.date,
          feed_id: entry.feed_id, feed_title: entry.feed_title,
          tags: read ? entry.tags.filter(tag => tag !== 'unread') : entry.tags.concat(['unread']),
          has_enclosures: entry.has_enclosures, summary: entry.summary, thumbnail: entry.thumbnail
        }
        return updated
      })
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

  private toggleStar(id: string, starred: boolean): void {
    this.rss?.patchTags(this.endpoint, {
      ids: [id],
      add_tags: starred ? [] : ['starred'],
      remove_tags: starred ? ['starred'] : []
    }).then(result => {
      if (result.kind !== 'ok') {
        this.notice = '星标操作失败'
      }
    })
  }

  private markAllRead(): void {
    const filter: RssEntryFilter = {
      feed_id: this.filter.feedId.length > 0 ? this.filter.feedId : undefined,
      tag: this.filter.starredOnly ? ['starred'] : [],
      unread: true
    }
    const request: RssTagRequest = {
      filter: filter,
      remove_tags: ['unread']
    }
    this.rss?.patchTags(this.endpoint, request).then(result => {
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
      this.screen = 1
    }
  }

  build() {
    Stack() {
      if (this.screen === 0) {
        RssFeedsScreen({
          feeds: this.feeds,
          status: this.status,
          onRefresh: () => this.refresh(),
          onOpenUnread: () => {
            this.filter = DEFAULT_FILTER
            this.screen = 1
            this.loadEntries(true)
          },
          onOpenFeed: (feed: RssFeed) => {
            this.filter = {
              feedId: feed.id, title: feed.title ?? feed.id,
              unreadOnly: false, starredOnly: false, query: ''
            }
            this.screen = 1
            this.loadEntries(true)
          }
        })
      } else if (this.screen === 1) {
        RssEntriesScreen({
          title: this.filter.title,
          entries: this.entries,
          hasMore: this.hasMore,
          updating: this.status?.update?.updating ?? false,
          pendingFeeds: this.status?.update?.pending_feeds ?? 0,
          unreadOnly: this.filter.unreadOnly,
          starredOnly: this.filter.starredOnly,
          onBack: () => {
            this.screen = 0
            this.loadFeeds()
          },
          onMarkAllRead: () => this.markAllRead(),
          onSearch: (query: string) => {
            this.filter = {
              feedId: this.filter.feedId, title: query.length > 0 ? `搜索：${query}` : this.filter.title,
              unreadOnly: false, starredOnly: this.filter.starredOnly, query: query
            }
            this.loadEntries(true)
          },
          onToggleUnread: () => {
            this.filter = {
              feedId: this.filter.feedId, title: this.filter.title,
              unreadOnly: !this.filter.unreadOnly, starredOnly: this.filter.starredOnly,
              query: this.filter.query
            }
            this.loadEntries(true)
          },
          onToggleStarred: () => {
            this.filter = {
              feedId: this.filter.feedId, title: this.filter.title,
              unreadOnly: this.filter.unreadOnly, starredOnly: !this.filter.starredOnly,
              query: this.filter.query
            }
            this.loadEntries(true)
          },
          onOpen: (entry: RssEntrySummary) => this.openArticle(entry),
          onReachEnd: () => this.loadEntries(false),
          onRefresh: () => this.refresh()
        })
      } else {
        RssArticleScreen({
          entry: this.article,
          onBack: () => {
            this.screen = 1
          },
          onToggleRead: () => {
            const article = this.article
            if (article) {
              this.setRead(article.id, !isUnread(article))
            }
          },
          onToggleStar: () => {
            const article = this.article
            if (article) {
              this.toggleStar(article.id, isStarred(article))
            }
          },
          onNext: () => this.nextUnread()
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
