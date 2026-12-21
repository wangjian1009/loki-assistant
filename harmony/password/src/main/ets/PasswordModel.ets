/** 固定长度掩码，避免泄露密码长度 */
export function maskPassword(): string {
  return '••••••••••••'
}

/** TOTP 验证码从中间加空格，便于照抄：592841 → 592 841 */
export function formatOtp(code: string): string {
  const half = Math.ceil(code.length / 2)
  return code.substring(0, half) + ' ' + code.substring(half)
}
