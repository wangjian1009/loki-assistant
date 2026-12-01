export interface StepRecord {
  sourceId: string
  date: string
  steps: number
}

export interface StepDay {
  date: string
  steps: number | null
}

export function dayLabel(date: string): string {
  return Number(date.slice(5, 7)) + '月' + Number(date.slice(8, 10)) + '日'
}

export function stepDays(records: StepRecord[], count: number, offset: number = 0): StepDay[] {
  const latest = records[0]
  if (!latest) { return [] }
  const indexed = new Map<string, number>()
  for (const record of records) {
    if (record.sourceId === latest.sourceId) {
      indexed.set(record.date, record.steps)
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
