export function adjacentSessionIndex(current: number, count: number, direction: number): number {
  if (current < 0 || current >= count || count < 2 || direction === 0) return -1
  return (current + direction + count) % count
}
