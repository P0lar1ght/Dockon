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

/**
 * 记着最后一次输入和「稍后」，一直看 `ready` 有没有刚变成真：新版刚下好的那一刻从零算空闲。
 * 不这样的话 App 开了十分钟以后才下好，一下好就弹（下好之前不记输入），正在打字也一样。
 */
export class IdleTracker {
  private lastInput: number;
  private snoozedUntil = 0;
  private wasReady = false;

  constructor(now: number) {
    this.lastInput = now;
  }

  input(now: number) {
    this.lastInput = now;
  }

  /** 「稍后」：从现在起重新算空闲，且 SNOOZE_MS 内不问。 */
  snooze(now: number) {
    this.lastInput = now;
    this.snoozedUntil = now + SNOOZE_MS;
  }

  shouldPrompt(now: number, ready: boolean, busy: boolean): boolean {
    if (ready && !this.wasReady) this.lastInput = Math.max(this.lastInput, now);
    this.wasReady = ready;
    return shouldPromptIdle({ now, lastInput: this.lastInput, ready, busy, snoozedUntil: this.snoozedUntil });
  }
}
