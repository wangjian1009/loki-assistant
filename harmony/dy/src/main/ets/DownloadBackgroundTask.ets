import { ApplicationStateChangeCallback, common, Want, wantAgent, WantAgent } from '@kit.AbilityKit'
import { backgroundTaskManager } from '@kit.BackgroundTasksKit'
import { Dy, DyCollectionSubscription, DyDownloadTask } from 'liblokiworkspace.so'

const THROTTLE_MS: number = 1000
const RETRY_BACKOFF_MS: number = 30000

// 应用退到后台且仍有下载任务时申请 dataTransfer 长时任务，回前台或下载结束后释放。
export class DownloadBackgroundTask {
  private readonly context: common.UIAbilityContext
  private dy?: Dy
  private subscription?: DyCollectionSubscription
  private stateCallback?: ApplicationStateChangeCallback
  private agent?: WantAgent
  private taskId?: number
  private foreground: boolean = true
  private running: boolean = false
  private busy: boolean = false
  private pending: boolean = false
  private detached: boolean = true
  private failedAt: number = 0
  private throttle: number = -1

  constructor(context: common.UIAbilityContext) {
    this.context = context
  }

  attach(dy: Dy): void {
    this.dy = dy
    this.detached = false
    // Workspace.dy() 每次都返回新的包装对象，只能按订阅是否存在判断幂等
    if (this.subscription) {
      this.schedule()
      return
    }
    try {
      backgroundTaskManager.off('continuousTaskCancel')
    } catch (_) {
      // 未注册过时注销会抛错，忽略
    }
    try {
      backgroundTaskManager.on('continuousTaskCancel', (info): void => {
        // 事件是应用级的，只处理自己申请的那一个长时任务
        if (this.taskId !== undefined && info.id !== this.taskId) {
          return
        }
        this.running = false
        this.taskId = undefined
        this.failedAt = Date.now()
        this.pending = true
        this.drain()
      })
    } catch (_) {
      // 重复注册会抛 401，不能让保活整体失效
    }
    const state: ApplicationStateChangeCallback = {
      onApplicationForeground: (): void => {
        this.foreground = true
        this.schedule()
      },
      onApplicationBackground: (): void => {
        // 要赶在进程冻结前申请，退后台方向不节流
        this.foreground = false
        this.pending = true
        this.drain()
      }
    }
    try {
      this.context.getApplicationContext().on('applicationStateChange', state)
      this.stateCallback = state
    } catch (_) {
      // 注册失败时按前台处理，不会误申请长时任务
    }
    this.subscription = dy.subscribe((): void => this.schedule())
  }

  detach(): void {
    this.detached = true
    if (this.throttle !== -1) {
      clearTimeout(this.throttle)
      this.throttle = -1
    }
    this.subscription?.cancel()
    this.subscription = undefined
    try {
      backgroundTaskManager.off('continuousTaskCancel')
    } catch (_) {
      // 未注册过时注销会抛错，忽略
    }
    if (this.stateCallback) {
      try {
        this.context.getApplicationContext().off('applicationStateChange', this.stateCallback)
      } catch (_) {
        // 注销失败不阻断后续释放
      }
      this.stateCallback = undefined
    }
    this.release().catch((): void => {})
  }

  // trailing 节流：吸收高频 publish 与前后台抖动，到点时按当下状态求值
  private schedule(): void {
    if (this.detached || this.throttle !== -1) {
      return
    }
    this.throttle = setTimeout((): void => {
      this.throttle = -1
      this.pending = true
      this.drain()
    }, THROTTLE_MS)
  }

  // 单一在途 + 脏标记：申请与释放都是异步的，同步比较 need 与 running 会漏释放
  private drain(): void {
    if (this.busy || !this.pending || this.detached) {
      return
    }
    this.busy = true
    this.pending = false
    const settle = (): void => {
      this.busy = false
      this.drain()
    }
    this.transition().then(settle, (error: Error): void => {
      console.error('切换后台下载任务失败：' + error.message)
      settle()
    })
  }

  private async transition(): Promise<void> {
    const need = this.computeNeed()
    if (need === this.running) {
      return
    }
    if (!need) {
      await this.release()
      return
    }
    // 失败后用时间退避而非永久放弃，否则冻结期间不再有回调，下载会一直无法自愈
    if (Date.now() - this.failedAt < RETRY_BACKOFF_MS) {
      return
    }
    await this.start()
  }

  private computeNeed(): boolean {
    if (this.foreground || !this.dy) {
      return false
    }
    return this.dy.offlineVideos().tasks.some((task: DyDownloadTask): boolean =>
      task.status !== 'completed' && task.status !== 'failed' && !task.waiting_for_connection)
  }

  private async start(): Promise<void> {
    try {
      if (!this.agent) {
        const want: Want = {
          bundleName: this.context.abilityInfo.bundleName,
          moduleName: this.context.abilityInfo.moduleName,
          abilityName: this.context.abilityInfo.name
        }
        const info: wantAgent.WantAgentInfo = {
          wants: [want],
          actionType: wantAgent.OperationType.START_ABILITY,
          requestCode: 0
        }
        this.agent = await wantAgent.getWantAgent(info)
      }
      const notification =
        await backgroundTaskManager.startBackgroundRunning(this.context, ['dataTransfer'], this.agent)
      this.running = true
      this.taskId = notification.continuousTaskId
    } catch (error) {
      this.failedAt = Date.now()
      console.error('申请后台下载任务失败：' + (error as Error).message)
      return
    }
    // 申请期间可能已 detach，补一次释放避免长时任务悬挂
    if (this.detached) {
      await this.release()
    }
  }

  private async release(): Promise<void> {
    const wasRunning = this.running
    this.running = false
    this.taskId = undefined
    if (!wasRunning) {
      return
    }
    try {
      await backgroundTaskManager.stopBackgroundRunning(this.context)
    } catch (error) {
      // 任务已被系统取消时再释放会报错，忽略
      console.error('释放后台下载任务失败：' + (error as Error).message)
    }
  }
}
