/**
 * 健康应用窗口加载与外观。
 *
 * 页面路由注册、宿主数据注入和系统栏配色全部在 health HAR 内维护；
 * entry 的 Ability 入口只调用 openHealthWindow，注入 Workspace 提供的数据入口。
 */
import { window } from '@kit.ArkUI'
import { HEALTH_BACKGROUND, HEALTH_MUTED, HEALTH_TEXT } from './HealthTrend'
import './pages/Health'
import { HealthHost } from './pages/Health'

/** 加载健康首页并设置窗口系统栏配色 */
export function openHealthWindow(windowStage: window.WindowStage, host: HealthHost): void {
  const storage = new LocalStorage()
  storage.setOrCreate('healthHost', host)
  windowStage.loadContentByName('Health', storage).then(async () => {
    const healthWindow = await windowStage.getMainWindow()
    await healthWindow.setWindowSystemBarProperties({
      statusBarColor: HEALTH_BACKGROUND, statusBarContentColor: HEALTH_TEXT,
      navigationBarColor: HEALTH_BACKGROUND, navigationBarContentColor: HEALTH_MUTED
    })
  }).catch((error: Error) => {
    console.error('打开个人健康页面失败：' + error.message)
  })
}
