// 经典对话流里一轮的正文，边跑边收成「步骤轨」：正在做的和刚做完的摊着，更早的收成一行；跑完全收。
// 一条细轨，一步一个小圆点（颜色和图标说这一步在干什么），短说明一行，长说明留正文、能单独展开，
// 产物照旧整宽露着，轨到「完成」那条线为止，下面是回复。顶上的时间带一步一段，按用时占宽，和步骤行联动。
// 平铺和步骤轨是同一棵树（只有 data-open 变）：产物里的 iframe 不会重挂，收放都有动画。
// 分步在 dock/steps.ts，颜色和尺寸在 styles.css「步骤轨」。

import { createContext, memo, useContext, useLayoutEffect, useRef, useState, type ComponentType, type CSSProperties, type ReactNode } from "react";
import {
  BookOpen,
  Bot,
  Brain,
  Brush,
  Check,
  ChevronRight,
  Globe,
  ListChecks,
  MessageCircleQuestion,
  PenLine,
  Search,
  Square,
  Terminal,
  Wrench,
  type LucideIcon,
} from "lucide-react";
import type { TurnItem, TurnStatus } from "dock-core";
import type { ActivityKind } from "dock-core/sketch";
import {
  fitsRow,
  onRail,
  recoveredCalls,
  settledSteps,
  stepFacts,
  STEPS_KEPT,
  titleParts,
  titleText,
  toneOf,
  type Step,
  type StepFacts,
  type TitlePart,
} from "../dock/steps";
import { formatElapsed } from "./chrome";

const ICONS: Partial<Record<ActivityKind, LucideIcon>> = {
  search: Search,
  read: BookOpen,
  browse: Globe,
  write: PenLine,
  run: Terminal,
  delegate: Bot,
  plan: ListChecks,
  recall: Brain,
  draw: Brush,
  wait: MessageCircleQuestion,
};

/** 长说明收起时露这么高；只多出一点点就不收了（为两行字点一下不值）。 */
const CLIP_PX = 132;
const CLIP_SLACK = 48;
/** 盖过 --dur-slow：动完把高度放开，之后内容再变高也不会被截。 */
const CLIP_SETTLE_MS = 280;

type ItemsView = ComponentType<{ items: TurnItem[] }>;

/** 对话流正贴着底部跟随。往上翻着看时是 false：这时候不收步骤，免得正在读的那段塌掉。 */
export const FollowingContext = createContext(true);

export function TurnSteps({
  steps,
  mode,
  rail,
  mounted,
  status,
  Items,
}: {
  steps: Step[];
  /** `live` 在跑：做完的先收；`done` 跑完：全收；`flat` 点开了「用时」：全摊开。 */
  mode: "live" | "done" | "flat";
  /** 收起时画步骤轨（见 steps.ts 的 hasRail）；否则收起就只剩产物和回复。 */
  rail: boolean;
  /** 过程看过了（跑着时看着，或点开过）：一直挂着，收起才有动画。 */
  mounted: boolean;
  status: TurnStatus;
  Items: ItemsView;
}) {
  const following = useContext(FollowingContext);
  const root = useRef<HTMLDivElement>(null);
  // 还没有轨就先别收：收了没有那一行，步骤会凭空消失。
  const due = mode === "done" ? steps.map((s) => s.key) : rail ? settledSteps(steps) : [];
  // 收起来的步。只增不减：收过的不会自己又摊开。打开旧会话时一上来就是收好的，不演一遍。
  const [folded, setFolded] = useState<ReadonlySet<string>>(() => new Set(due));
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set());
  const [seen, setSeen] = useState<ReadonlySet<string>>(new Set());
  const [full, setFull] = useState<ReadonlySet<string>>(new Set());
  const [revealed, setRevealed] = useState(false);
  const [hot, setHot] = useState<string | null>(null);
  /** 摊着时亲手点过展开 / 收起的步。 */
  const touched = useRef(new Set<string>());
  const lastMode = useRef(mode);

  // 每次画完看一眼有没有该收的。往上翻着看、（跑着时）正选着字就先不收，回到底部再补上；
  // 自己点「用时」收起来的照收。
  useLayoutEffect(() => {
    const closed = lastMode.current === "flat" && mode !== "flat";
    lastMode.current = mode;
    if (mode === "flat") return;
    const next = due.filter((key) => !folded.has(key));
    if (!next.length) return;
    if (!closed && (!following || (mode === "live" && selecting(root.current)))) return;
    // 里面有你点开的东西：收成一行，但这一步留着展开，看着的不消失。
    const keep = next.filter((key) => touched.current.has(key) && hasOpenCard(root.current, key));
    setFolded(new Set([...folded, ...next]));
    if (!keep.length) return;
    setSeen((s) => new Set([...s, ...keep]));
    setOpened((s) => new Set([...s, ...keep]));
  });

  const done = mode === "done";
  const flat = mode === "flat";
  const redone = recoveredCalls(steps.flatMap((s) => s.parts.flatMap((p) => p.items)));
  const facts = new Map(steps.map((s) => [s.key, stepFacts(s, redone)]));
  const all = steps.filter((s) => onRail(s, facts.get(s.key)!));
  const stops = all.filter((s) => folded.has(s.key));
  const early = stops.length > STEPS_KEPT + 1 ? stops.slice(0, stops.length - STEPS_KEPT) : [];
  const earlyKeys = new Set(early.map((s) => s.key));
  const replyKey = steps.find((s) => s.reply)?.key;
  const lastKey = stops[stops.length - 1]?.key;

  const toggle = (key: string) => {
    setSeen((s) => new Set(s).add(key));
    setOpened((s) => flip(s, key));
  };

  return (
    // 间距放在每块里面跟着一起收：收起的块不能再各占一份 gap。
    <div ref={root} className="-mb-3 flex flex-col">
      {rail && (
        <TimeBand
          steps={all}
          facts={facts}
          open={done}
          hot={hot}
          onHot={setHot}
          onPick={(key) => {
            if (earlyKeys.has(key)) setRevealed(true);
            if (!opened.has(key)) toggle(key);
          }}
        />
      )}
      {/* 先挂着（收着），攒够了才有展开的动画。 */}
      {rail && stops.length > 1 && (
        <div className="fold" data-open={!flat && early.length > 0}>
          <div>
            <EarlyRow
              steps={early}
              facts={facts}
              open={revealed}
              hot={hot !== null && earlyKeys.has(hot) && !revealed}
              onToggle={() => setRevealed((v) => !v)}
            />
          </div>
        </div>
      )}
      {steps.map((step, n) => {
        const f = facts.get(step.key)!;
        const stop = onRail(step, f);
        const spread = flat || !folded.has(step.key);
        const railed = rail && !spread;
        const asRow = stop && (step.said === null || fitsRow(step.said.text));
        const visible = railed && stop && (revealed || !earlyKeys.has(step.key));
        const isOpen = opened.has(step.key);
        const body = step.said !== null && !asRow;
        const hidden = step.parts.some((p) => !p.shown);
        const first = early.length === 0 && step.key === stops[0]?.key;
        const tail = step.key === lastKey && !(done && replyKey) && !isOpen;
        const saidOpen = spread || step.reply || (body && visible);
        const onRailText = body && stop && railed;
        const heat = { onMouseEnter: () => setHot(step.key), onMouseLeave: () => setHot(null) };
        return (
          <div
            key={step.key}
            data-step={step.key}
            // 轨到这儿断开、下面接着摊开的那一步：隔开一点。
            data-after-rail={mode === "live" && spread && n > 0 && folded.has(steps[n - 1].key)}
            className="step flex flex-col"
            onClickCapture={(e) => {
              if (spread && (e.target as HTMLElement).closest("button")?.querySelector(".rotate-open")) touched.current.add(step.key);
            }}
            {...(railed && stop ? heat : {})}
          >
            {rail && step.key === replyKey && (
              <div className="fold" data-open={done}>
                <div>
                  <EndLine status={status} />
                </div>
              </div>
            )}
            {asRow && (
              <div className="fold" data-open={visible}>
                <div>
                  <StepRow
                    step={step}
                    facts={f}
                    open={isOpen}
                    hot={hot === step.key}
                    first={first}
                    last={tail}
                    // 只有收着东西才能点：模型的话本来就整句折行露着，点开不会多出什么。
                    expandable={hidden}
                    onToggle={() => toggle(step.key)}
                  />
                </div>
              </div>
            )}
            {step.said && (
              <div className="fold" data-open={saidOpen}>
                <div>
                  <div
                    className={`step-said ${onRailText ? "rail-line" : ""}`}
                    data-railed={onRailText}
                    data-hot={onRailText && hot === step.key}
                    data-first={first}
                    data-last={tail}
                  >
                    {onRailText && <Node kind={f.kind} className="absolute left-0 top-[9px]" />}
                    {/* 收成一行的那些：正文没看过就不挂（长会话打开时少画几十段）。 */}
                    {(step.reply || mounted || (body && visible)) && (
                      <Clip
                        clip={onRailText && !full.has(step.key)}
                        footer={(tall) =>
                          onRailText &&
                          (tall || f.calls > 0) && (
                            <div className="-ml-1.5 flex flex-wrap items-center gap-x-1 pt-1">
                              {tall && (
                                <SmallButton open={full.has(step.key)} onClick={() => setFull((s) => flip(s, step.key))} accent>
                                  {full.has(step.key) ? "收起全文" : "展开全文"}
                                </SmallButton>
                              )}
                              {hidden && f.calls > 0 && (
                                <SmallButton open={isOpen} onClick={() => toggle(step.key)}>
                                  <Meta facts={f} />
                                </SmallButton>
                              )}
                            </div>
                          )
                        }
                      >
                        <Said item={step.said} Items={Items} />
                      </Clip>
                    )}
                  </div>
                </div>
              </div>
            )}
            {step.parts.map((part) =>
              part.shown ? (
                <div key={part.key} className={`flex flex-col gap-3 pb-3 ${railed ? "pt-1.5" : ""}`}>
                  <Part items={part.items} Items={Items} />
                </div>
              ) : (
                <div key={part.key} className="fold" data-open={spread || (visible && isOpen)}>
                  <div>
                    <div className={`step-work ${railed ? "rail-line" : ""}`} data-railed={railed} data-through="true">
                      {(mounted || seen.has(step.key)) && <Part items={part.items} Items={Items} />}
                    </div>
                  </div>
                </div>
              ),
            )}
          </div>
        );
      })}
    </div>
  );
}

function flip(set: ReadonlySet<string>, key: string): ReadonlySet<string> {
  const next = new Set(set);
  if (!next.delete(key)) next.add(key);
  return next;
}

/** 正选着这一轮里的字。 */
function selecting(root: HTMLElement | null): boolean {
  const s = window.getSelection();
  return !!s && !s.isCollapsed && !!root && s.containsNode(root, true);
}

function hasOpenCard(root: HTMLElement | null, key: string): boolean {
  return !!root?.querySelector(`[data-step="${CSS.escape(key)}"] .step-work .rotate-open[data-open="true"]`);
}

/** 悬停联动会重画整条轨：条目没变就别跟着画。 */
const Part = memo(function Part({ items, Items }: { items: TurnItem[]; Items: ItemsView }) {
  return <Items items={items} />;
});
const Said = memo(function Said({ item, Items }: { item: TurnItem; Items: ItemsView }) {
  return <Items items={[item]} />;
});

/** 轨上的圆点：颜色和图标说这一步主要在干什么；没动手的是一个小实心点。 */
function Node({ kind, className = "" }: { kind: ActivityKind | null; className?: string }) {
  const Icon = kind ? (ICONS[kind] ?? Wrench) : null;
  return (
    <span className={`step-node ${className}`} data-act={toneOf(kind)} aria-hidden>
      {Icon ? <Icon size={11} strokeWidth={2.25} /> : <span className="step-dot" />}
    </span>
  );
}

/** 「3 条命令 · 1 次失败 · 12s」。 */
function Meta({ facts }: { facts: StepFacts }) {
  return (
    <>
      {facts.did && <span className="step-did">{facts.did}</span>}
      <Failures {...facts} />
      {facts.ms >= 1000 && <span className="step-time tabular-nums">{formatElapsed(facts.ms)}</span>}
    </>
  );
}

/** 红点只给没解决的；失败过、后来做成了的是灰点。 */
function Failures({ failed, recovered }: { failed: number; recovered: number }) {
  if (!failed && !recovered) return null;
  const text = failed ? `${failed} 次失败` : `${recovered} 次重试成功`;
  const title = [failed && `${failed} 次失败，后来也没做成`, recovered && `${recovered} 次失败过，后来做成了`].filter(Boolean).join("；");
  return (
    <span className="flex items-center gap-1" title={title}>
      <span className={`size-[5px] rounded-full ${failed ? "bg-[#e5484d]" : "bg-ink-5"}`} />
      <span className="step-failed-text">{text}</span>
    </span>
  );
}

function StepRow({
  step,
  facts,
  open,
  hot,
  first,
  last,
  expandable,
  onToggle,
}: {
  step: Step;
  facts: StepFacts;
  open: boolean;
  /** 时间带上正指着这一步。 */
  hot: boolean;
  first: boolean;
  last: boolean;
  expandable: boolean;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      disabled={!expandable}
      aria-expanded={expandable ? open : undefined}
      onClick={onToggle}
      className="step-row rail-line group/step"
      data-hot={hot}
      data-first={first}
      data-last={last}
    >
      <Node kind={facts.kind} />
      <span className={`min-w-0 flex-1 text-[13.5px] leading-5 ${
          // 模型说的话折行不截断（收成一行的最多两行左右，窄栏里多几行也不丢字）。
          // 自动分出来的段，标题是我们写的，不是模型说的：淡一档，收着时截成一行。
          open ? "break-words text-ink" : step.said ? "break-words text-ink-2" : "truncate text-ink-3"
        }`}
      >
        <Title parts={step.said ? titleParts(step.said.text) : facts.title} />
      </span>
      <span className="flex h-5 shrink-0 items-center gap-2 text-[12px] text-ink-4">
        <Meta facts={step.said ? facts : { ...facts, did: `${facts.calls} 次` }} />
        {expandable && <ChevronRight size={13} data-open={open} className="rotate-open shrink-0 text-ink-5 group-hover/step:text-ink-3" />}
      </span>
    </button>
  );
}

function Title({ parts }: { parts: TitlePart[] }) {
  return (
    <>
      {parts.map((p, i) =>
        p.code ? (
          <code key={i} className="rounded-[4px] bg-fill px-1 py-px font-mono text-[12px]">
            {p.text}
          </code>
        ) : (
          p.text
        ),
      )}
    </>
  );
}

/** 「前面 N 步」：圆点换成竖着的几粒小点，颜色是里面那些步在干的事。 */
function EarlyRow({
  steps,
  facts,
  open,
  hot,
  onToggle,
}: {
  steps: Step[];
  facts: Map<string, StepFacts>;
  open: boolean;
  hot: boolean;
  onToggle: () => void;
}) {
  const all = steps.map((s) => facts.get(s.key)!);
  const kinds = [...new Set(all.map((f) => toneOf(f.kind)))].slice(0, 3);
  while (kinds.length < 3) kinds.push(kinds[kinds.length - 1] ?? "other");
  const calls = all.reduce((n, f) => n + f.calls, 0);
  const failed = all.reduce((n, f) => n + f.failed, 0);
  return (
    <button type="button" aria-expanded={open} onClick={onToggle} className="step-row rail-line group/step" data-hot={hot} data-first="true">
      <span className="flex size-5 shrink-0 flex-col items-center justify-center gap-[3px]" aria-hidden>
        {kinds.map((k, i) => (
          <span key={i} className="step-dot" data-act={k} />
        ))}
      </span>
      <span className="min-w-0 flex-1 truncate text-[13.5px] leading-5 text-ink-3">前面 {steps.length} 步</span>
      <span className="flex h-5 shrink-0 items-center gap-2 text-[12px] text-ink-4">
        {calls > 0 && <span className="step-did">{calls} 次操作</span>}
        <Failures failed={failed} recovered={all.reduce((n, f) => n + f.recovered, 0)} />
        <ChevronRight size={13} data-open={open} className="rotate-open shrink-0 text-ink-5 group-hover/step:text-ink-3" />
      </span>
    </button>
  );
}

/** 轨到这里为止，下面是回复。 */
function EndLine({ status }: { status: TurnStatus }) {
  const ok = status === "completed";
  return (
    <div className="rail-line flex h-9 items-center gap-2.5 [--node-top:8px]" data-last="true" aria-hidden>
      <span className="step-node" data-act={ok ? "done" : "other"}>
        {ok ? <Check size={12} strokeWidth={2.75} /> : <Square size={8} strokeWidth={3} />}
      </span>
      <span className="h-px flex-1 bg-gradient-to-r from-line-strong to-transparent" />
    </div>
  );
}

/**
 * 时间带：代替「用时」下面那条分隔线。一步一段，宽度是它用的时间，颜色是它在干的事。
 * 指着一段，对应的步骤行亮起来，右上角写它是哪一步；点一下展开那一步。键盘走步骤行，这里不重复给。
 */
function TimeBand({
  steps,
  facts,
  open,
  hot,
  onHot,
  onPick,
}: {
  steps: Step[];
  facts: Map<string, StepFacts>;
  open: boolean;
  hot: string | null;
  onHot: (key: string | null) => void;
  onPick: (key: string) => void;
}) {
  const [pointing, setPointing] = useState(false);
  const total = steps.reduce((n, s) => n + facts.get(s.key)!.ms, 0);
  const at = pointing ? steps.find((s) => s.key === hot) : undefined;
  const f = at && facts.get(at.key)!;
  return (
    <div className="time-band" data-open={open} aria-hidden onMouseLeave={() => (setPointing(false), onHot(null))}>
      {at && f && (
        <span className="enter-fade pointer-events-none absolute bottom-full right-0 flex h-5 max-w-[60%] items-center gap-1.5 text-[12px] text-ink-3">
          <span className="min-w-0 truncate">{at.said ? titleText(at.said.text.trim().split("\n")[0]) : f.title.map((p) => p.text).join("")}</span>
          {f.ms >= 1000 && <span className="shrink-0 tabular-nums text-ink-4">{formatElapsed(f.ms)}</span>}
        </span>
      )}
      {steps.map((s, i) => {
        const { ms, kind } = facts.get(s.key)!;
        return (
          <span
            key={s.key}
            className="time-seg"
            data-act={toneOf(kind)}
            data-hot={hot === s.key}
            data-dim={hot !== null && hot !== s.key}
            // 再短的一步也看得见、点得到：宽度最少占 2%。
            style={{ flexGrow: total ? Math.max(ms / total, 0.02) : 1, "--i": Math.min(i, 12) } as CSSProperties}
            onMouseEnter={() => (setPointing(true), onHot(s.key))}
            onClick={() => onPick(s.key)}
          />
        );
      })}
    </div>
  );
}

function SmallButton({ open, onClick, accent = false, children }: { open: boolean; onClick: () => void; accent?: boolean; children: ReactNode }) {
  return (
    <button
      type="button"
      aria-expanded={open}
      onClick={onClick}
      className={`motion-colors flex h-6 items-center gap-1.5 rounded-md px-1.5 text-[12px] hover:bg-hover ${accent ? "font-medium text-accent" : "text-ink-4 hover:text-ink-2"}`}
    >
      {children}
      <ChevronRight size={12} data-open={open} className="rotate-open shrink-0 opacity-60" />
    </button>
  );
}

/** 太高的正文收到固定高度、底边淡出；收放按真实高度走动画，动完放开（之后图、代码块变高不会被截）。 */
function Clip({ clip, footer, children }: { clip: boolean; footer: (tall: boolean) => ReactNode; children: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  const inner = useRef<HTMLDivElement>(null);
  // null = 还没量过：量到之前不动高度，第一次量完直接定到位（冷开旧会话不演一遍收起）。
  const [tall, setTall] = useState<boolean | null>(null);
  const clipped = clip && tall === true;
  const was = useRef<boolean | null>(null);

  useLayoutEffect(() => {
    const el = inner.current;
    if (!el) return;
    const measure = () => setTall(el.offsetHeight > CLIP_PX + CLIP_SLACK);
    measure();
    const seen = new ResizeObserver(measure);
    seen.observe(el);
    return () => seen.disconnect();
  }, []);

  useLayoutEffect(() => {
    const el = box.current;
    if (!el || tall === null) return;
    const before = was.current;
    was.current = clipped;
    if (before === clipped) return;
    if (before === null) {
      el.style.maxHeight = clipped ? `${CLIP_PX}px` : "none";
      return;
    }
    const height = inner.current?.offsetHeight ?? 0;
    el.style.maxHeight = `${clipped ? height : CLIP_PX}px`;
    void el.offsetHeight; // 先落到起点高度，过渡才有得走。
    el.style.maxHeight = `${clipped ? CLIP_PX : height}px`;
    if (clipped) return;
    const timer = setTimeout(() => (el.style.maxHeight = "none"), CLIP_SETTLE_MS);
    return () => clearTimeout(timer);
  }, [clipped, tall === null]);

  return (
    <>
      <div ref={box} className="step-clip" data-clipped={clipped}>
        <div ref={inner}>{children}</div>
      </div>
      {footer(tall === true)}
    </>
  );
}
