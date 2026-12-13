import { workScheduler } from '@kit.BackgroundTasksKit'
import { ArchiveHost } from './ArchiveHost'

export const ARCHIVE_RETRY_WORK_ID = 28101
export const ARCHIVE_NETWORK_WORK_ID = 28102

function registerArchiveWork(work: workScheduler.WorkInfo): void {
  try {
    workScheduler.startWork(work)
  } catch (_) {
    // 重复注册时沿用系统已有的任务。
  }
}

export function scheduleArchive(bundleName: string): void {
  const work: workScheduler.WorkInfo = {
    workId: ARCHIVE_NETWORK_WORK_ID,
    bundleName,
    abilityName: 'ArchiveWorkAbility',
    networkType: workScheduler.NetworkType.NETWORK_TYPE_ANY,
    isPersisted: true
  }
  // 网络满足条件即可调度首次提交。电脑仍不可用时由周期任务兜底。
  registerArchiveWork(work)
  registerArchiveWork({
    workId: ARCHIVE_RETRY_WORK_ID,
    bundleName,
    abilityName: work.abilityName,
    networkType: work.networkType,
    isPersisted: true,
    isRepeat: true,
    repeatCycleTime: 20 * 60 * 1000
  })
}

export async function resumeArchive(host: ArchiveHost, bundleName: string): Promise<void> {
  const archive = await host.openArchive()
  if (await archive.pending() === 0) return
  scheduleArchive(bundleName)
  await host.prepare()
  archive.resume()
}
