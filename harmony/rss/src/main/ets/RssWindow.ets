/**
 * RSS 阅读窗口加载与外观。
 *
 * 页面路由注册、宿主数据注入和系统栏配色在 rss HAR 内维护；
 * entry 的 RssAbility 只调用 openRssWindow 注入 Workspace 提供的数据入口。
 */
import { window } from '@kit.ArkUI'
import { RSS_BACKGROUND, RSS_MUTED, RSS_TEXT } from './RssTheme'
import './pages/Rss'
import { RssHost } from './pages/Rss'

/** 加载 RSS 首页并设置窗口系统栏配色 */
export function openRssWindow(windowStage: window.WindowStage, host: RssHost): void {
  const storage = new LocalStorage()
  storage.setOrCreate('rssHost', host)
  windowStage.loadContentByName('Rss', storage).then(async () => {
    const rssWindow = await windowStage.getMainWindow()
    await rssWindow.setWindowSystemBarProperties({
      statusBarColor: RSS_BACKGROUND, statusBarContentColor: RSS_TEXT,
      navigationBarColor: RSS_BACKGROUND, navigationBarContentColor: RSS_MUTED
    })
  }).catch((error: Error) => {
    console.error('打开 RSS 阅读页面失败：' + error.message)
  })
}
