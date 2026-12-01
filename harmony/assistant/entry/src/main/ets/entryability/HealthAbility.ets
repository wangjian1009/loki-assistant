import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { HEALTH_BACKGROUND, HEALTH_MUTED, HEALTH_TEXT } from 'health'

export default class HealthAbility extends UIAbility {
  onWindowStageCreate(windowStage: window.WindowStage): void {
    windowStage.loadContent('pages/Health').then(async () => {
      const healthWindow = await windowStage.getMainWindow()
      await healthWindow.setWindowSystemBarProperties({
        statusBarColor: HEALTH_BACKGROUND, statusBarContentColor: HEALTH_TEXT,
        navigationBarColor: HEALTH_BACKGROUND, navigationBarContentColor: HEALTH_MUTED
      })
    }).catch((error: Error) => {
      console.error('打开个人健康页面失败：' + error.message)
    })
  }
}
