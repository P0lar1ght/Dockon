// 什么时候弹「退出并安装」（components/AppUpdate.tsx 的 IdleUpdatePrompt）：新版下好了、
// 没有会话在跑或在等你、这扇窗有一阵没人动、也没被「稍后」压着。纯函数，方便测。

/** 没人动多久算空闲。 */
export const IDLE_FOR_MS = 10 * 60_000;
/** 点「稍后」之后多久再问。 */
export const SNOOZE_MS = 2 * 3600_000;

export interface IdleInput {
  now: number;
  /** 这扇窗最后一次有键盘 / 鼠标 / 滚动的时刻。 */
  lastInput: number;
  /** 新版已经下好。 */
  ready: boolean;
  /** 有会话在跑或在等人（审批、提问）。 */
  busy: boolean;
  /** 「稍后」压到这个时刻。 */
  snoozedUntil: number;
}

export function shouldPromptIdle({ now, lastInput, ready, busy, snoozedUntil }: IdleInput): boolean {
  return ready && !busy && now >= snoozedUntil && now - lastInput >= IDLE_FOR_MS;
}
