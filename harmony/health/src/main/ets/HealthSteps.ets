import { MetricRecord, SourceKind } from 'liblokiworkspace.so'

export interface StepDay {
  date: string
  steps: number | null
}

export function dayLabel(date: string): string {
  return Number(date.slice(5, 7)) + '月' + Number(date.slice(8, 10)) + '日'
}

/** 按最新记录的来源过滤步数记录，以最新日期为终点生成连续天数组 */
export function stepDays(records: MetricRecord[], count: number, offset: number = 0): StepDay[] {
  const latest = records[0]
  if (!latest) { return [] }
  const indexed = new Map<string, number>()
  const account = records.find(record => record.source.kind === SourceKind.HuaweiHealth &&
    record.source.deviceType !== 'huawei_health')
  for (const record of records) {
    if (record.source.id === latest.source.id ||
      (latest.source.kind === SourceKind.HuaweiHealth && record.source.kind === SourceKind.HuaweiHealth &&
        (record.source.deviceType === 'huawei_health' ||
          (latest.source.deviceType === 'huawei_health' && record.source.id === account?.source.id)))) {
      indexed.set(record.date, Math.round(record.value))
    }
  }
  const end = Date.parse(latest.date + 'T00:00:00Z')
  const days: StepDay[] = []
  for (let index = count - 1; index >= 0; index--) {
    const date = new Date(end - (index + offset) * 86400000).toISOString().slice(0, 10)
    days.push({ date, steps: indexed.get(date) ?? null })
  }
  return days
}

export function stepScale(days: StepDay[]): number {
  let largest = 0
  for (const day of days) {
    largest = Math.max(largest, day.steps ?? 0)
  }
  if (largest === 0) { return 1 }
  const unit = Math.pow(10, Math.floor(Math.log10(largest)))
  return Math.ceil(largest / unit) * unit
}
