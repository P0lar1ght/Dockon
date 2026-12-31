import type { Turn } from "dock-core";

/**
 * 被插话截开的这一段还在接着跑吗？
 *
 * 插话时网关先结束当前这一段（`turn/completed { steered }`），再拿插话开下一段。
 * 顺着后面连着被截开的段往下找到最后一段：它还在跑，或者下一段还没来，就是还在接着跑——
 * 这一段别当成结束了的轮次折起来，不然插话前做到一半的过程一下子全看不见了。
 */
export function steerContinues(turns: readonly Turn[], index: number): boolean {
  let j = index;
  if (!turns[j]?.steered) return false;
  while (turns[j].steered && j + 1 < turns.length) j++;
  return turns[j].steered === true || turns[j].status === "running";
}
