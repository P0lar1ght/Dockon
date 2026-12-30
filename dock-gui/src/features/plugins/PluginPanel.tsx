// 插件面板：右侧面板槽里的一种（kind `plugin:<面板 id>`）。设计：wonder-ui/plugins/ Picker（acm）。
// - 头栏同别的面板：拖手 · 插件图标 + 标题 … 分屏 · 新窗口 | 关闭。正文在 SurfaceBody。
// - 插件自己关了面板（动作回 closed、或面板被注销）：收起，会话区顶部轻提示。

import { useState } from "react";
import { X } from "lucide-react";
import { PluginIcon } from "../../components/icons";
import { IconButton } from "../../components/chrome";
import { PanelHeader } from "../../components/PanelHeader";
import { ToolRow } from "../../components/ToolPanel";
import { useFeatureHost, type PanelProps, type PanelEntryGroupProps, type SplitGroupProps } from "../registry";
import { surfaceIdOf, surfaceKind } from "./panelKind";
import { looseStatus, statusOfPanel, type PanelStatus } from "./place";
import { useStatusItems } from "./status";
import { SurfaceBody } from "./SurfaceBody";
import { useSurfaces } from "./surfaces";

export function PluginPanel({ kind, sessionId, onClose, lead, controls, detached = false }: PanelProps) {
  const id = surfaceIdOf(kind) ?? "";
  const host = useFeatureHost();
  const [title, setTitle] = useState<string | null>(null);
  const name = title ?? id;
  return (
    <aside className="glass-pane enter-fade relative flex min-h-0 min-w-0 flex-1 flex-col bg-[#fafafa]">
      <PanelHeader className="flex h-11 shrink-0 items-center gap-2 border-b border-[#ececf0] px-3">
        {lead}
        <PluginIcon data-fold="title" size={16} className="shrink-0 text-ink-3" />
        <span data-fold="title" className="shrink-0 text-[13px] font-semibold text-ink">{name}</span>
        <div className="min-w-2 flex-1" data-tauri-drag-region />
        {controls}
        <span data-fold="end" className="mx-0.5 h-4 w-px bg-line" />
        <IconButton icon={X} label={`关闭${name}`} fold="end" size={14} onClick={onClose} className="size-7 text-ink-4" />
      </PanelHeader>
      <SurfaceBody
        id={id}
        threadId={sessionId}
        detached={detached}
        onTitle={setTitle}
        onClosed={() => {
          host.toast(`${name} 已关闭面板`);
          onClose();
        }}
      />
    </aside>
  );
}

/** 分屏菜单里的「插件面板」一组：没有插件面板时整组不出现。 */
export function PluginSplitGroup({ open, onSplit, close }: SplitGroupProps) {
  const surfaces = useSurfaces();
  if (surfaces.length === 0) return null;
  return (
    <>
      <div className="mx-2.5 my-1 h-px bg-line-soft" />
      <div className="px-2.5 pb-1 pt-1.5 text-[11px] font-medium text-ink-4">插件面板</div>
      {surfaces.map((s) => {
        const kind = surfaceKind(s.id);
        const opened = open.includes(kind);
        return (
          <button
            key={s.id}
            type="button"
            disabled={opened}
            onClick={() => {
              close();
              onSplit(kind);
            }}
            className="motion-colors flex h-8 w-full items-center gap-2.5 rounded-md px-2.5 text-left hover:bg-hover disabled:hover:bg-transparent"
          >
            <PluginIcon size={14} className={opened ? "text-ink-5" : "text-ink-3"} />
            <span className={`min-w-0 truncate text-[13px] ${opened ? "text-ink-5" : "text-ink"}`}>{s.title}</span>
            <span className={`min-w-0 flex-1 truncate text-[11px] ${opened ? "text-ink-5" : "text-ink-4"}`}>{s.id}</span>
            {opened && <span className="shrink-0 text-[11px] text-ink-5">已打开</span>}
          </button>
        );
      })}
    </>
  );
}

const NOTE_DOT: Partial<Record<PanelStatus["tone"], string>> = {
  success: "bg-[#34c759]",
  accent: "bg-accent",
  warning: "bg-[#ff9f0a]",
  danger: "bg-[#ff3b30]",
};

/** 插件现在的状态：有色调的前面一个点，文字用插件的原文。 */
function StatusNote({ text, tone }: PanelStatus) {
  return (
    <span className="flex min-w-0 items-center gap-1.5 text-[11px] leading-4 text-ink-4">
      {NOTE_DOT[tone] && <span className={`size-1.5 shrink-0 rounded-full ${NOTE_DOT[tone]}`} />}
      <span className="truncate">{text}</span>
    </span>
  );
}

/** 右侧工具面板里的「插件面板」一组：挂着的插件各一行；没有就整组不出现。 */
export function PluginEntryGroup({ onOpen, threadId }: PanelEntryGroupProps) {
  const surfaces = useSurfaces();
  const items = useStatusItems(threadId);
  const loose = looseStatus(surfaces, items);
  if (surfaces.length === 0 && loose.length === 0) return null;
  return (
    <>
      <div className="mx-1 my-1.5 h-px bg-line-soft" />
      <div className="px-1 pb-1 pt-1.5 text-[11px] font-medium text-ink-4">插件</div>
      {surfaces.map((s) => {
        const status = statusOfPanel(s, items);
        return (
          <ToolRow
            key={s.id}
            icon={PluginIcon}
            label={s.title}
            hint={status ? undefined : s.id}
            note={status && <StatusNote {...status} />}
            title={`${s.title} · ${s.id}`}
            onClick={() => onOpen(surfaceKind(s.id))}
          />
        );
      })}
      {/* 只有状态、没有面板的插件：看得到就行，点不开。 */}
      {loose.map((i) => (
        <div key={i.id} title={i.tooltip ?? i.text} className="flex min-h-7 items-center px-2.5">
          <StatusNote text={i.text} tone={i.tone} />
        </div>
      ))}
    </>
  );
}
