// 一轮跑完之后收成「步骤轨」（components/TurnSteps.tsx）：模型每说一句就是一步，后面跟着的工具归这一步。
// 一直不说话的长过程按在做的事自动分段（看了一阵 → 开始改 → 去跑），标题写查了什么、改了哪些文件。
// 只往后追加：跑着时已有的步、段不会换 key，跑着和跑完是同一棵树（产物里的 iframe 不重挂）。
// 纯函数。测试在 dock-gui/test/steps.test.ts。

import type { TurnItem } from "dock-core";
import type { ActivityKind } from "dock-core/sketch";
import { calledTool } from "../components/toolCall.ts";
import { activityOfTool } from "./activity.ts";
import { programLabel } from "./programLabel.ts";

type TextItem = Extract<TurnItem, { kind: "text" }>;
type ToolItem = Extract<TurnItem, { kind: "tool" }>;

/** 一步里挨着的一段：过程（跟着步骤收）或产物（始终露着）。 */
export interface StepPart {
  key: string;
  shown: boolean;
  items: TurnItem[];
}

export interface Step {
  key: string;
  /** 这一步开头说的话；没说话就动手的（一轮开头、自动分出来的段）没有。 */
  said: TextItem | null;
  /** 这轮的回复（之后没有再动手）：不进步骤轨。 */
  reply: boolean;
  parts: StepPart[];
}

/** 收起时最多露出最近这么多步，更早的并成「前面 N 步」。 */
export const STEPS_KEPT = 5;
/**
 * 一句话占的宽度不超过这么多（汉字、全角符号算两份，别的算一份）、又没有列表代码这些排版，收成一行；
 * 其余留正文。步骤行一行放得下三十来个汉字，这个数大约是两行：按字数算会把整句中文截成半句。
 */
const ROW_WIDTH = 120;

/**
 * 自动分段：一段里动手够这么多次，换了一类事（看 / 改 / 跑）就另起一段；到上限不换也另起。
 * 说过话的那一步宽一些：几次操作本来就是一件事，拆开反而碎。
 */
const SPLIT = { silent: { pure: 3, mixed: 4, max: 6 }, said: { pure: 6, mixed: 6, max: 8 } };

/** 只看已经来了的条目，之后再来什么都不改前面的分法：换了段工具卡会重挂。 */
export function buildSteps(items: readonly TurnItem[], replyAt: number, shown: (i: TurnItem) => boolean): Step[] {
  const steps: Step[] = [];
  let tones: Tone[] = [];
  let lastShown = false;
  items.forEach((item, n) => {
    if (item.kind === "text") {
      steps.push({ key: item.id, said: item, reply: n >= replyAt, parts: [] });
      tones = [];
      lastShown = false;
      return;
    }
    if (!steps.length) steps.push({ key: "lead", said: null, reply: false, parts: [] });
    const show = shown(item);
    if (item.kind === "tool") {
      const tone = toneOf(kindOfCall(item));
      const limit = steps[steps.length - 1].said ? SPLIT.said : SPLIT.silent;
      const enough = tones.length >= (new Set(tones).size === 1 ? limit.pure : limit.mixed);
      const turned = enough && tone !== tones[tones.length - 1];
      // 挨着的产物（并行派的几个子代理合成一张卡）不拆开。
      if ((turned || tones.length >= limit.max) && !(show && lastShown)) {
        steps.push({ key: `auto:${item.id}`, said: null, reply: false, parts: [] });
        tones = [];
      }
      tones.push(tone);
    }
    lastShown = show;
    const { parts } = steps[steps.length - 1];
    const last = parts[parts.length - 1];
    if (last?.shown === show) last.items.push(item);
    else parts.push({ key: item.id, shown: show, items: [item] });
  });
  return steps;
}

/** 收起时画不画步骤轨：中途说过话，或自动分出了两段以上。只有一段的，「用时」后面写着次数就够了。 */
export function hasRail(steps: readonly Step[]): boolean {
  const silent = steps.filter((s) => !s.said && s.parts.some((p) => p.items.some((i) => i.kind === "tool")));
  return silent.length > 1 || steps.some((s) => s.said && !s.reply);
}

const BLOCK = /^\s*(?:[-*+]\s|\d+[.)]\s|#{1,6}\s|>|\||```|~~~|\$\$)/m;

/** 收成一行还是留正文：有排版、有链接和图、分了行、太长的都留正文。 */
export function fitsRow(text: string): boolean {
  const t = text.trim();
  return widthOf(t) <= ROW_WIDTH && !t.includes("\n") && !BLOCK.test(t) && !/\]\(|https?:\/\/|\$\$/.test(t);
}

/** 汉字、假名、韩文、全角符号占两份。 */
const WIDE = /[\u1100-\u115f\u2e80-\ua4cf\uac00-\ud7a3\uf900-\ufaff\ufe30-\ufe4f\uff00-\uff60\uffe0-\uffe6]/u;
const widthOf = (text: string): number => [...text].reduce((n, c) => n + (WIDE.test(c) ? 2 : 1), 0);

export interface TitlePart {
  text: string;
  code: boolean;
}

/** 一行标题：去掉强调符号和收尾标点；`code` 单独给出来，界面按行内代码画。 */
export function titleParts(text: string): TitlePart[] {
  const flat = text.trim().replace(/[。：:.，,；;]+$/, "");
  return flat
    .split(/(`[^`]+`)/)
    .filter(Boolean)
    .map((p) =>
      p.length > 2 && p.startsWith("`") && p.endsWith("`")
        ? { text: p.slice(1, -1), code: true }
        : { text: p.replace(/\*\*|__|~~/g, ""), code: false },
    );
}

export const titleText = (text: string): string => titleParts(text).map((p) => p.text).join("");

const LOOKS: readonly [RegExp, ActivityKind][] = [
  [/^(rg|grep|find|fd|ls|tree|which)$/, "search"],
  [/^(cat|head|tail|less|wc|stat|file)$/, "read"],
];

/** 这次调用算在干什么。命令行里纯看的（`rg`、`cat`）算搜 / 读，别的都算跑命令。 */
export function kindOfCall(item: ToolItem): ActivityKind {
  const { name, args } = calledTool(item);
  const kind = activityOfTool(name);
  if (kind !== "run" || typeof args.command !== "string") return kind;
  const line = args.command.trim().replace(/^cd\s+\S+\s*&&\s*/, "");
  // 接了别的命令、写了文件的说不准，照实算跑命令。
  if (/[;>&\n]/.test(line)) return "run";
  return LOOKS.find(([re]) => re.test(line.split(/\s+/)[0]))?.[1] ?? "run";
}

/** 颜色只分四类：看、改、跑、其他；具体在干什么交给图标。 */
export type Tone = "look" | "edit" | "run" | "other";
const TONES: Partial<Record<ActivityKind, Tone>> = {
  search: "look",
  read: "look",
  browse: "look",
  recall: "look",
  write: "edit",
  draw: "edit",
  run: "run",
};
export const toneOf = (kind: ActivityKind | null): Tone => (kind && TONES[kind]) || "other";

const str = (v: unknown): string => (typeof v === "string" ? v.trim() : "");

/** 算不算「同一件事」：同一条命令、改 / 读同一个文件；别的要工具和参数都一样。 */
function sameWork(item: ToolItem): string {
  const { name, args } = calledTool(item);
  const command = str(args.command);
  if (command) return `${name}:${command}`;
  const kind = activityOfTool(name);
  const file = str(args.target_file) || str(args.file_path) || str(args.path);
  if (file && (kind === "read" || kind === "write")) return `${kind}:${file}`;
  return `${name}:${JSON.stringify(args)}`;
}

/** 失败过、但这一轮后来又做成了的调用（id）。认不准是不是同一件事的不算，照样当失败提醒。 */
export function recoveredCalls(items: readonly TurnItem[]): Set<string> {
  const done = new Set<string>();
  const out = new Set<string>();
  for (let n = items.length - 1; n >= 0; n--) {
    const i = items[n];
    if (i.kind !== "tool") continue;
    if (i.status === "completed") done.add(sameWork(i));
    else if (isFailed(i) && done.has(sameWork(i))) out.add(i.id);
  }
  return out;
}

const isFailed = (i: ToolItem) => i.status === "denied" || (i.status === "failed" && !foundNothing(i));

const GREPS = new Set(["grep", "egrep", "fgrep", "rg", "ag", "git grep"]);
/** `grep` 没搜到也退 1，又没有别的输出：是没找到，不是失败（真出错退 2）。 */
function foundNothing(item: ToolItem): boolean {
  const { args } = calledTool(item);
  const command = str(args.command);
  return !!command && GREPS.has(programLabel(command) ?? "") && /^exit (?:exit status: )?1$/.test(item.output.trim());
}

/** 跑着时最近这么多步摊着：正在做的，和刚做完的那一步。 */
const LIVE_STEPS = 2;

/** 跑着时可以先收起来的步：不是最近几步，里面也没有还在跑、还在等你的。 */
export function settledSteps(steps: readonly Step[]): string[] {
  const busy = (i: TurnItem) => (i.kind === "tool" && i.status === "running") || (i.kind === "permission" && i.decision === null);
  return steps
    .slice(0, -LIVE_STEPS)
    .filter((s) => !s.reply && !s.parts.some((p) => p.items.some(busy)))
    .map((s) => s.key);
}

const VERBS: Partial<Record<ActivityKind, string>> = {
  search: "查找",
  read: "查看",
  browse: "浏览",
  write: "修改",
  run: "运行",
  draw: "绘制",
  recall: "翻记忆",
  plan: "更新计划",
  delegate: "派活",
};

const base = (path: string): string => path.replace(/\/+$/, "").split("/").pop() ?? path;
/** 一样东西的名字太长就截断：标题只有一行。 */
const SUBJECT_CHARS = 28;

/** 这次调用对着什么：文件名、搜的词、跑的程序、网站。说不清的给空。 */
export function subjectOf(item: ToolItem): string {
  const { args } = calledTool(item);
  const kind = kindOfCall(item);
  const command = str(args.command);
  let subject = "";
  if (command) {
    if (kind === "run") subject = programLabel(command) ?? "";
    else {
      const line = command.replace(/^cd\s+\S+\s*&&\s*/, "").split("|")[0];
      const words = (line.match(/"[^"]*"|'[^']*'|\S+/g) ?? []).slice(1).filter((w) => !w.startsWith("-")).map((w) => w.replace(/^['"]|['"]$/g, ""));
      subject = kind === "read" ? base(words[words.length - 1] ?? "") : (words[0] ?? "");
    }
  } else {
    const file = str(args.target_file) || str(args.file_path) || str(args.path);
    const url = /^https?:\/\/([^/?#]+)/.exec(str(args.url))?.[1];
    subject = str(args.pattern) || str(args.query) || (file && base(file)) || url || "";
  }
  subject = subject.split("\n")[0].trim();
  // `ls .` 这种没说出什么。
  if (/^[./~]*$/.test(subject)) return "";
  return subject.length > SUBJECT_CHARS ? `${subject.slice(0, SUBJECT_CHARS - 1)}…` : subject;
}

const COUNTED: Partial<Record<ActivityKind, (n: number) => string>> = {
  run: (n) => `${n} 条命令`,
  read: (n) => `读 ${n} 次`,
  search: (n) => `查找 ${n} 次`,
  write: (n) => `修改 ${n} 次`,
  browse: (n) => `浏览 ${n} 次`,
  delegate: (n) => `派活 ${n} 次`,
};

export interface StepFacts {
  /** 这一步主要在干什么；没动手的是 `null`。 */
  kind: ActivityKind | null;
  calls: number;
  /** 失败了、后来也没做成的。 */
  failed: number;
  /** 失败过、后来做成了的（见 recoveredCalls）。 */
  recovered: number;
  /** 从第一次思考 / 动手到最后一次结束。 */
  ms: number;
  /** 做了什么：只有一种时说清是什么，混着的说总数。 */
  did: string;
  /** 没说话的那一步拿它当标题：「修改 a.ts、b.ts 等」。 */
  title: TitlePart[];
}

export function stepFacts(step: Step, redone: ReadonlySet<string> = new Set()): StepFacts {
  const counts = new Map<ActivityKind, number>();
  const spent = new Map<ActivityKind, number>();
  const subjects = new Map<ActivityKind, Set<string>>();
  let failed = 0;
  let recovered = 0;
  let calls = 0;
  let from = Infinity;
  let to = 0;
  for (const part of step.parts) {
    for (const i of part.items) {
      if (i.kind !== "tool" && i.kind !== "reasoning") continue;
      from = Math.min(from, i.startedAt);
      to = Math.max(to, i.endedAt ?? i.startedAt);
      if (i.kind !== "tool") continue;
      const kind = kindOfCall(i);
      counts.set(kind, (counts.get(kind) ?? 0) + 1);
      spent.set(kind, (spent.get(kind) ?? 0) + Math.max(0, (i.endedAt ?? i.startedAt) - i.startedAt));
      const subject = subjectOf(i);
      if (subject) subjects.set(kind, (subjects.get(kind) ?? new Set()).add(subject));
      calls++;
      if (redone.has(i.id)) recovered++;
      else if (isFailed(i)) failed++;
    }
  }
  const ranked = [...counts].sort((a, b) => b[1] - a[1]);
  // 改了东西的一步就是「改」：前后看几眼、跑一下都是为它。别的看时间花在哪（时间带按它上色），一样长看次数。
  const longest = [...ranked].sort((a, b) => spent.get(b[0])! - spent.get(a[0])!)[0];
  const kind = counts.has("write") ? "write" : (longest?.[0] ?? null);
  const say = ([k, n]: [ActivityKind, number]) => COUNTED[k]?.(n) ?? `${n} 次操作`;
  return {
    kind,
    calls,
    failed,
    recovered,
    ms: Math.max(0, to - from) || 0,
    did: ranked.length === 0 ? "" : ranked.length === 1 ? say(ranked[0]) : `${calls} 次操作`,
    title: kind ? titleOf(kind, [...(subjects.get(kind) ?? [])], calls) : [],
  };
}

/** 一行里最多点几样东西的名，再多写「等」。 */
const NAMED = 2;

function titleOf(kind: ActivityKind, subjects: string[], calls: number): TitlePart[] {
  const verb = VERBS[kind];
  if (!verb || !subjects.length) return [{ text: verb ? `${verb} ${calls} 次` : `${calls} 次操作`, code: false }];
  const names = subjects.slice(0, NAMED).flatMap((s, i) => [{ text: i ? " " : `${verb} `, code: false }, { text: s, code: true }]);
  return subjects.length > NAMED ? [...names, { text: " 等", code: false }] : names;
}

/** 这一步在轨上有没有一行：说过话的，或者没说话但动过手的。回复不在轨上。 */
export const onRail = (step: Step, facts: StepFacts): boolean => !step.reply && (step.said !== null || facts.calls > 0);
