// 侧栏「插件」整页。左栏按用户级 / 当前项目 / 其他项目 / Dock 自带列目录，右边看状态、界面、改源码、改设置卡。
// 有界面的（Dock App、面板）先给看界面：和会话右侧打开的是同一个，会话用正在看的那个。宿主只留位置，画法由功能登记。
// 启停、删除、重新加载走现成的 plugin/enable、plugin/delete。源码按绝对路径经 fs/read、fs/write 改，
// 不绑会话（见 files.ts）。设置卡由功能登记的表单画，宿主不认识具体字段。
// Dock 自带的 harness（系统提示、规约、记忆、循环守卫…）源码随 Dock 更新、启动时重写：这里只读、不能删，
// 要改就 plugin/customize 复制一份到用户级（同名盖住它，删掉那份自带的又回来）。

import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import { FolderOpen, LoaderCircle, PanelRight, RotateCw, Search, Trash2 } from "lucide-react";
import { PluginIcon } from "../icons";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { fileEditorEntry, pluginInterfaceEntry, pluginSettingsPanelEntry } from "../../features/registry";
import { dock } from "../../dock/client";
import { useApp } from "../../dock/store";
import {
  errorText,
  pluginCustomize,
  pluginDelete,
  pluginEnable,
  pluginList,
  type DiskPlugin,
  type PluginListing,
} from "../../dock/settingsApi";
import { EmptyCard } from "../navPage";
import {
  ErrorLine,
  Loading,
  Modal,
  Pill,
  Segmented,
  Toggle,
  secondaryButton,
  smallButton,
  useLoad,
} from "../settings/ui";
import { canSavePluginFiles, declaredGrants, isConflict, loadPluginFiles, readPluginFile, savePluginFile, type PluginFile, type PluginWorkspace } from "./files";
import { HtmlPreview } from "./htmlPreview";
import { PluginRole } from "./PluginRole";
import { WorkflowPane, type WorkflowScript } from "./WorkflowFlow";

const tilde = (p: string) => p.replace(/^\/Users\/[^/]+/, "~");
const scopeLabel = (p: DiskPlugin) => (p.scope === "bundled" ? "Dock 自带" : p.scope === "user" ? "用户级" : "项目级");
const baseName = (p: string) => p.replace(/\/+$/, "").split("/").pop() || p;
const dangerButton = "motion-colors flex h-7 items-center rounded-md bg-[#ff3b30] px-2.5 text-[11.5px] font-medium text-white hover:bg-[#e0352b]";

function norm(p: string): string {
  let s = p.replace(/\\/g, "/").replace(/\/+$/, "");
  if (s.startsWith("/private/")) s = s.slice("/private".length);
  return s;
}

/** 一个永久插件现在是什么状态：只看 Dock 给的字段。 */
function diskState(p: DiskPlugin): { label: string; kind: "green" | "gray" | "orange" | "red"; title?: string } {
  if (p.running && p.error) return { label: "运行中 · 上次重载失败", kind: "orange", title: "新版没跑起来，仍在运行上一版" };
  if (p.error) return { label: "加载失败", kind: "red" };
  if (p.shadowedBy) return { label: "被同名插件占用", kind: "orange", title: `已经装着 ${tilde(p.shadowedBy)}` };
  if (!p.enabled) return { label: "已停用", kind: "gray" };
  if (p.untrusted) return { label: "待确认", kind: "orange", title: "项目自带的插件，第一次加载（或文件改过之后）要点头。点「加载」就是同意" };
  if (p.running && p.fault) return { label: "运行中 · 出错", kind: "orange", title: `${p.fault.hook} 出错 ${p.fault.count} 次` };
  if (p.running) return { label: "运行中", kind: "green" };
  if (p.loaded) return { label: "已停止", kind: "gray" };
  return { label: "未加载", kind: "gray", title: "打开这个项目的会话时自动加载；也可以现在就加载" };
}

let lastPath: string | null = null;

const NO_IDS: ReadonlySet<string> = new Set();

/** 右边看什么：插件画出来的界面，还是它的文件。 */
type Pane = "interface" | "files";

export function PluginsPage({
  insetLeft,
  cwd,
  threadId,
  onOpenPanel,
  intent,
}: {
  insetLeft: boolean;
  cwd: string | null;
  /** 正在看的会话：界面里的「当前会话」就是它。 */
  threadId: string | null;
  /** 离开这一页，回会话右侧打开这个面板。 */
  onOpenPanel: (kind: string) => void;
  /** 打开时选中谁（按插件 id，选正在跑的那份）；`key` 变了算新的一次。 */
  intent?: { id: string; key: number } | null;
}) {
  const remote = !!useApp().remote;
  const list = useLoad(pluginList);
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string | null>(lastPath);
  const [flowName, setFlowName] = useState<string | null>(null);
  const [flows, setFlows] = useState<WorkflowScript[]>([]);
  const [flowError, setFlowError] = useState<string | null>(null);
  const [flowTick, setFlowTick] = useState(0);
  const [busy, setBusy] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [guard, setGuard] = useState<{ text: string; run: () => void } | null>(null);
  const dirtyRef = useRef(false);
  const ui = pluginInterfaceEntry();
  const withUi = ui ? ui.useIds() : NO_IDS;

  useEffect(() => {
    lastPath = selected;
  }, [selected]);

  useEffect(() => {
    let alive = true;
    dock.call<{ workflows: WorkflowScript[] }>("workflow/catalog", cwd ? { cwd } : {}).then(
      (r) => {
        if (!alive) return;
        setFlows(r.workflows ?? []);
        setFlowError(null);
      },
      (e) => {
        if (!alive) return;
        setFlowError(errorText(e));
      },
    );
    return () => {
      alive = false;
    };
  }, [cwd, flowTick]);

  const data = list.data;
  const plugins = data?.disk ?? [];
  const current = useMemo(() => (selected ? plugins.find((p) => p.path === selected) ?? null : null), [plugins, selected]);

  const ask = (text: string, run: () => void) => {
    if (!dirtyRef.current) run();
    else setGuard({ text, run });
  };

  const pick = (path: string) => {
    if (path === selected && !flowName) return;
    ask("源码有没保存的修改。", () => {
      dirtyRef.current = false;
      setConfirmDelete(false);
      setFlowName(null);
      setSelected(path);
    });
  };

  // 列表到了再选；同一次意图只选一回，之后用户点别的不跟他抢。
  const intentDone = useRef<number | null>(null);
  useEffect(() => {
    if (!intent || intentDone.current === intent.key || !data) return;
    intentDone.current = intent.key;
    const row = plugins.find((p) => p.id === intent.id && p.running) ?? plugins.find((p) => p.id === intent.id);
    if (row) pick(row.path);
  }, [intent, data]);

  const pickFlow = (name: string) => {
    if (name === flowName) return;
    ask("源码有没保存的修改。", () => {
      dirtyRef.current = false;
      setConfirmDelete(false);
      setSelected(null);
      setFlowName(name);
    });
  };

  const act = async (path: string, f: () => Promise<PluginListing>) => {
    setBusy(path);
    try {
      const r = await f();
      list.set(r);
      if (!r.disk.some((p) => p.path === path)) setSelected((cur) => (cur === path ? null : cur));
    } catch (e) {
      // 没成也变了：「上次重载失败」和原因记在列表里，切走再回来还看得到。
      void list.reload();
      throw e;
    } finally {
      setBusy(null);
    }
  };

  return (
    <div
      className={`glass-pane glass-page enter-fade absolute inset-0 z-20 flex min-h-0 min-w-0 bg-white ${insetLeft ? "pt-11" : ""}`}
      data-tauri-drag-region
    >
      <aside className="flex w-[280px] shrink-0 flex-col border-r border-line">
        <div className="flex shrink-0 flex-col gap-2 border-b border-line px-3 pb-3 pt-3" data-tauri-drag-region>
          <div className="flex items-center justify-between gap-2">
            <span className="text-[13px] font-semibold text-ink">插件</span>
            <button
              type="button"
              onClick={() => {
                void list.reload();
                setFlowTick((n) => n + 1);
              }}
              className="text-[11.5px] text-ink-4 hover:text-ink-2"
              title="重新读取目录"
            >
              刷新
            </button>
          </div>
          <label className="glass-field flex h-8 items-center gap-2 rounded-lg bg-[#eaebee] px-2.5">
            <Search size={13} className="shrink-0 text-ink-4" />
            <input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="搜索名称或用途"
              className="min-w-0 flex-1 bg-transparent text-[12.5px] text-ink outline-none placeholder:text-ink-4"
            />
          </label>
        </div>
        <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-2 py-2">
          {list.loading && !data && <Loading />}
          {list.error && <ErrorLine>读不到插件：{list.error}</ErrorLine>}
          {data && (
            <PluginList
              data={data}
              cwd={cwd}
              query={query}
              selected={flowName ? null : selected}
              onPick={pick}
            />
          )}
          <WorkflowList flows={flows} error={flowError} query={query} selected={flowName} onPick={pickFlow} />
        </div>
      </aside>
      <section className="flex min-h-0 min-w-0 flex-1 flex-col">
        {flowName && flows.find((w) => w.name === flowName) ? (
          <WorkflowPane key={flowName} item={flows.find((w) => w.name === flowName)!} />
        ) : !current ? (
          <EmptyCard icon={PluginIcon} title={plugins.length ? "选一个插件" : "还没有插件"} body="插件是一个目录：source.rhai，加上可选的 plugin.toml。用户级放在 ~/.dock/plugins，项目级放在项目的 .dock/plugins。" />
        ) : (
          <PluginDetail
            key={current.path}
            plugin={current}
            plugins={plugins}
            remote={remote}
            hasUi={current.running ? (withUi && withUi.has(current.id)) : false}
            threadId={threadId}
            onOpenPanel={onOpenPanel}
            busy={busy === current.path}
            confirmDelete={confirmDelete}
            onConfirmDelete={setConfirmDelete}
            onPick={pick}
            onDirty={(v) => {
              dirtyRef.current = v;
            }}
            onAct={(f) => act(current.path, f)}
          />
        )}
      </section>
      {guard && (
        <Modal onClose={() => setGuard(null)}>
          <span className="text-[15px] font-semibold text-ink">{guard.text}</span>
          <span className="text-[12.5px] text-ink-4">离开会丢掉编辑器里还没写盘的内容。</span>
          <div className="flex justify-end gap-2">
            <button type="button" onClick={() => setGuard(null)} className={secondaryButton}>
              留在这里
            </button>
            <button
              type="button"
              onClick={() => {
                const run = guard.run;
                setGuard(null);
                run();
              }}
              className={dangerButton}
            >
              丢掉修改
            </button>
          </div>
        </Modal>
      )}
    </div>
  );
}

function PluginList({
  data,
  cwd,
  query,
  selected,
  onPick,
}: {
  data: PluginListing;
  cwd: string | null;
  query: string;
  selected: string | null;
  onPick: (path: string) => void;
}) {
  const q = query.trim().toLowerCase();
  const match = (p: DiskPlugin) => !q || `${p.id} ${p.name} ${p.purpose}`.toLowerCase().includes(q);
  const here = cwd ? norm(cwd) : "";
  const isCurrent = (p: DiskPlugin) => !!here && !!p.project && (norm(p.project) === here || here.startsWith(`${norm(p.project)}/`) || norm(p.project).startsWith(`${here}/`));
  const user = data.disk.filter((p) => p.scope === "user" && match(p));
  const bundled = data.disk.filter((p) => p.scope === "bundled" && match(p));
  const projectPlugins = data.disk.filter((p) => p.scope === "project" && match(p));
  const currentRows = projectPlugins.filter(isCurrent);
  const rest = new Map<string, DiskPlugin[]>();
  for (const p of projectPlugins) {
    if (isCurrent(p) || !p.project) continue;
    rest.set(p.project, [...(rest.get(p.project) ?? []), p]);
  }
  const empty = user.length + currentRows.length + rest.size + bundled.length === 0;
  return (
    <div className="flex flex-col gap-3">
      {(!q || user.length > 0) && (
        <Group title="用户级" hint={tilde(data.userRoot)} rows={user} selected={selected} onPick={onPick} empty={q ? undefined : "还没有"} />
      )}
      {currentRows.length > 0 && <Group title="当前项目" hint={baseName(cwd || "")} rows={currentRows} selected={selected} onPick={onPick} />}
      {[...rest].map(([project, rows]) => (
        <Group key={project} title={baseName(project)} hint={tilde(project)} rows={rows} selected={selected} onPick={onPick} />
      ))}
      {bundled.length > 0 && <Group title="Dock 自带" hint={data.bundledRoot ? tilde(data.bundledRoot) : undefined} rows={bundled} selected={selected} onPick={onPick} />}
      {empty && <div className="px-2 py-3 text-[12px] text-ink-4">{q ? "没有匹配的插件" : "打开过的项目里还没有 .dock/plugins"}</div>}
    </div>
  );
}

function WorkflowList({
  flows,
  error,
  query,
  selected,
  onPick,
}: {
  flows: WorkflowScript[];
  error: string | null;
  query: string;
  selected: string | null;
  onPick: (name: string) => void;
}) {
  const q = query.trim().toLowerCase();
  const rows = flows.filter((w) => !q || `${w.name} ${w.description}`.toLowerCase().includes(q));
  if (!error && rows.length === 0 && q) return null;
  return (
    <div className="mt-3 flex flex-col gap-0.5">
      <div className="px-2 pb-1 text-[11px] font-semibold text-ink-4">工作流</div>
      {error && <ErrorLine>{error}</ErrorLine>}
      {rows.map((w) => {
        const on = w.name === selected;
        return (
          <button
            key={w.name}
            type="button"
            onClick={() => onPick(w.name)}
            className={`flex flex-col gap-0.5 rounded-lg px-2 py-1.5 text-left ${on ? "bg-[#0a84ff14]" : "hover:bg-hover"}`}
          >
            <span className={`truncate font-mono text-[12.5px] ${on ? "text-accent" : "text-ink"}`}>{w.name}</span>
            {w.description && <span className="truncate text-[11px] text-ink-4">{w.description}</span>}
          </button>
        );
      })}
      {!error && rows.length === 0 && <div className="px-2 py-1 text-[12px] text-ink-4">还没有</div>}
    </div>
  );
}

function Group({
  title,
  hint,
  rows,
  selected,
  onPick,
  empty,
}: {
  title: string;
  hint?: string;
  rows: DiskPlugin[];
  selected: string | null;
  onPick: (path: string) => void;
  empty?: string;
}) {
  return (
    <div className="flex flex-col gap-0.5">
      <div className="flex items-baseline gap-2 px-2 pb-1">
        <span className="shrink-0 text-[11px] font-semibold whitespace-nowrap text-ink-4">{title}</span>
        {hint && <span className="min-w-0 truncate font-mono text-[10.5px] text-ink-5">{hint}</span>}
      </div>
      {rows.length === 0 && empty && <div className="px-2 py-1 text-[12px] text-ink-4">{empty}</div>}
      {rows.map((p) => {
        const st = diskState(p);
        const on = p.path === selected;
        return (
          <button
            key={p.path}
            type="button"
            onClick={() => onPick(p.path)}
            className={`flex flex-col gap-0.5 rounded-lg px-2 py-1.5 text-left ${on ? "bg-[#0a84ff14]" : "hover:bg-hover"}`}
          >
            <span className="flex items-center gap-2">
              <span className={`min-w-0 truncate font-mono text-[12.5px] ${on ? "text-accent" : "text-ink"}`}>{p.id}</span>
              <Pill kind={st.kind} title={st.title}>
                {st.label}
              </Pill>
            </span>
            {p.purpose && <span className="truncate text-[11px] text-ink-4">{p.purpose}</span>}
          </button>
        );
      })}
    </div>
  );
}

function PluginDetail({
  plugin,
  plugins,
  remote,
  hasUi,
  threadId,
  onOpenPanel,
  busy,
  confirmDelete,
  onConfirmDelete,
  onPick,
  onDirty,
  onAct,
}: {
  plugin: DiskPlugin;
  plugins: DiskPlugin[];
  remote: boolean;
  /** 现在有没有界面能看；还没问到是 `null`。 */
  hasUi: boolean | null;
  threadId: string | null;
  onOpenPanel: (kind: string) => void;
  busy: boolean;
  confirmDelete: boolean;
  onConfirmDelete: (v: boolean) => void;
  onPick: (path: string) => void;
  onDirty: (v: boolean) => void;
  onAct: (f: () => Promise<PluginListing>) => Promise<void>;
}) {
  const st = diskState(plugin);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [reloadNote, setReloadNote] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);
  const Settings = pluginSettingsPanelEntry();
  const ui = pluginInterfaceEntry();
  // 刚选中时定一次：有界面先看界面，出了错先看文件。之后插件启停、换版都不替用户翻页。
  const [pane, setPane] = useState<Pane | null>(null);
  if (pane === null && hasUi !== null) setPane(hasUi && !plugin.error && !plugin.fault ? "interface" : "files");
  const shown = hasUi ? pane : pane && "files";
  // 文件那页打开过就留着（只是藏起来）：没保存的修改不丢。
  const [filesOpened, setFilesOpened] = useState(false);
  if (shown === "files" && !filesOpened) setFilesOpened(true);
  const bundled = plugin.scope === "bundled";
  const canLoad = plugin.enabled && !plugin.loaded && !plugin.shadowedBy && !plugin.error;
  const canReload = plugin.enabled && plugin.loaded;
  const owner = plugin.shadowedBy ? plugins.find((p) => norm(p.path) === norm(plugin.shadowedBy!)) : undefined;

  /** 回成没成；没成的原因写在页头。 */
  const run = async (f: () => Promise<PluginListing>): Promise<boolean> => {
    setActionError(null);
    setReloadNote(null);
    try {
      await onAct(f);
      return true;
    } catch (e) {
      setActionError(errorText(e));
      return false;
    }
  };

  /** 重新加载成功几次了：文件那页跟着重读。 */
  const [reloads, setReloads] = useState(0);
  const reload = async () => {
    if (!(await run(() => pluginEnable(plugin.path, true)))) return;
    setReloads((n) => n + 1);
    setReloadNote("已按目录里的最新文件重新加载。");
  };

  // 复制到用户级之后选中复制出来的那份：要改的是它。
  const customize = () =>
    run(async () => {
      const r = await pluginCustomize(plugin.path);
      setTimeout(() => onPick(r.path));
      return r;
    });

  return (
    <>
      <div className="flex shrink-0 flex-col gap-3 border-b border-line px-6 py-4" data-tauri-drag-region>
        <div className="flex items-start justify-between gap-3">
          <div className="flex min-w-0 flex-col gap-1">
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-mono text-[15px] font-semibold text-ink">{plugin.id}</span>
              {plugin.name && plugin.name !== plugin.id && <span className="text-[13px] text-ink-2">{plugin.name}</span>}
              <Pill kind={st.kind} title={st.title}>
                {st.label}
              </Pill>
              <Pill>{scopeLabel(plugin)}</Pill>
            </div>
            {plugin.purpose && <span className="text-[12.5px] text-ink-3">{plugin.purpose}</span>}
            <span className="truncate font-mono text-[11px] text-ink-4" title={plugin.path}>
              {tilde(plugin.path)}
            </span>
          </div>
          <div className="flex shrink-0 flex-wrap items-center justify-end gap-2">
            {!remote && (
              <button type="button" onClick={() => revealItemInDir(plugin.path).catch(() => {})} className={smallButton} title="在访达中显示">
                <FolderOpen size={12} />
                访达
              </button>
            )}
            {canLoad && (
              <button type="button" disabled={busy} onClick={() => run(() => pluginEnable(plugin.path, true))} className={smallButton} title="现在就装上并运行。项目插件第一次加载就是同意这份内容">
                {busy && <LoaderCircle size={11} className="animate-spin" />}
                加载
              </button>
            )}
            {canReload && (
              <button
                type="button"
                disabled={busy}
                onClick={() => void reload()}
                className={smallButton}
                title="按目录里最新的文件重新加载。新版跑不起来时上一版照跑"
              >
                {busy ? <LoaderCircle size={11} className="animate-spin" /> : <RotateCw size={11} />}
                重新加载
              </button>
            )}
            <Toggle
              on={plugin.enabled}
              label={plugin.enabled ? "停用" : "启用"}
              disabled={busy || (!!plugin.error && !plugin.loaded)}
              onChange={(v) => run(() => pluginEnable(plugin.path, v))}
            />
            {bundled && !plugin.shadowedBy && (
              <button type="button" disabled={busy} onClick={customize} className={smallButton} title="复制到 ~/.dock/plugins 并换上它：同名的那份盖住自带的，在那份里改。之后不再跟着 Dock 更新">
                {busy && <LoaderCircle size={11} className="animate-spin" />}
                复制一份来改
              </button>
            )}
            {bundled ? null : confirmDelete ? (
              <span className="enter-fade flex items-center gap-1.5">
                <button type="button" onClick={() => onConfirmDelete(false)} className={smallButton}>
                  取消
                </button>
                <button
                  type="button"
                  onClick={() => {
                    onConfirmDelete(false);
                    run(() => pluginDelete(plugin.path));
                  }}
                  className={dangerButton}
                >
                  删除目录
                </button>
              </span>
            ) : (
              <button type="button" aria-label="删除" title="停掉并删除这个目录" onClick={() => onConfirmDelete(true)} className="rounded-md p-1.5 text-ink-4 hover:bg-[#ff3b3014] hover:text-[#ff3b30]">
                <Trash2 size={13} />
              </button>
            )}
          </div>
        </div>
        {plugin.error && <div className="rounded-lg border border-[#fee2e2] bg-[#fef2f2] px-3 py-2 text-xs break-words text-[#d70015]">{plugin.error}</div>}
        {plugin.fault && (
          <div className="flex flex-col gap-1 rounded-lg border border-[#fee2e2] bg-[#fef2f2] px-3 py-2 text-xs text-[#d70015]">
            <span className="font-medium">
              {plugin.fault.hook} 出错 {plugin.fault.count} 次
              {plugin.fault.guard && "：没法判断一次调用行不行，会改东西的都会先问你。修好重新加载，或者停用它"}
            </span>
            <span className="font-mono whitespace-pre-wrap break-words">{plugin.fault.message}</span>
          </div>
        )}
        {actionError && !(plugin.error && actionError.includes(plugin.error)) && <div className="text-xs text-[#d70015]">{actionError}</div>}
        {reloadNote && <div className="text-xs text-[#248a3d]">{reloadNote}</div>}
        {owner && (
          <button type="button" onClick={() => onPick(owner.path)} className="self-start text-[12px] text-accent hover:underline">
            同名插件正在跑 {owner.id}（{tilde(owner.path)}）
          </button>
        )}
        {bundled && (
          <span className="text-[12px] text-ink-3">
            {plugin.id === "harness"
              ? "Dock 的默认行为都在这里，每个预设都带着，源码只读。只想关掉其中一样就用「配置」里的开关；整个停用的话，系统提示、规约、记忆这些全都没有。「复制一份来改」的那份会盖住它，之后不再跟着 Dock 更新。"
              : // 连着 0.4.0 的 Dock 时，系统提示、记忆…各是一颗自带插件。
                "Dock 自带的插件：源码随 Dock 更新，这里只读。想改就「复制一份来改」，复制到用户级的那份会盖住它；停用后这部分行为就没有了。预设的插件名单管不住它。"}
          </span>
        )}
        {/* 只有真装上的那份才是在盖住自带的；没装上（自带的在跑）时上面的「同名插件正在跑」已经说明了。 */}
        {!bundled && plugin.policy && plugin.loaded && (
          <span className="text-[12px] text-ink-3">盖住了 Dock 自带的 {plugin.id}。删掉这份，自带的那份就回来。</span>
        )}
        {plugin.untrusted && <span className="text-[12px] text-ink-3">待确认：点「加载」就是同意现在这份文件。之后只改实现不用再点；多挂一个钩子或多声明一个 HTTP 主机要再同意一次。</span>}
        <div className="flex min-h-5 items-center gap-3">
          {hasUi && shown && (
            <Segmented
              value={shown}
              options={[
                { value: "interface", label: "界面" },
                { value: "files", label: dirty ? "文件 ·" : "文件", title: dirty ? "有没保存的修改" : undefined },
              ]}
              onChange={setPane}
            />
          )}
          {Settings && (
            <button type="button" onClick={() => setSettingsOpen((v) => !v)} className="text-[12px] font-medium text-accent hover:underline">
              {settingsOpen ? "收起配置" : "配置"}
            </button>
          )}
          {ui && shown === "interface" && (
            <button type="button" onClick={() => onOpenPanel(ui.kindOf(plugin.id))} className={`${smallButton} ml-auto`} title="回到会话，在右侧打开它">
              <PanelRight size={12} />
              在会话旁打开
            </button>
          )}
        </div>
      </div>
      {Settings && settingsOpen && (
        <div className="thin-scroll max-h-[40%] shrink-0 overflow-y-auto border-b border-line">
          <Settings pluginId={plugin.id} />
        </div>
      )}
      {ui && shown === "interface" && <ui.View pluginId={plugin.id} threadId={threadId} />}
      {filesOpened && (
        <div className={shown === "files" ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
          <SourcePane
            plugin={plugin}
            readOnly={bundled}
            onDirty={(v) => {
              setDirty(v);
              onDirty(v);
            }}
            reloads={reloads}
            onReload={() => void reload()}
          />
        </div>
      )}
    </>
  );
}

const LANGS: Record<string, string> = { rhai: "Rhai", toml: "TOML", html: "HTML", htm: "HTML", md: "Markdown", js: "JavaScript", mjs: "JavaScript", css: "CSS", json: "JSON" };

function SourcePane({
  plugin,
  readOnly = false,
  onDirty,
  reloads,
  onReload,
}: {
  plugin: DiskPlugin;
  /** 只看不改（Dock 自带的插件：源码启动时会被重写，改了也留不住）。 */
  readOnly?: boolean;
  onDirty: (v: boolean) => void;
  /** 变了就重读文件（插件按盘上的重新加载过）。 */
  reloads: number;
  onReload: () => void;
}) {
  const [workspace, setWorkspace] = useState<PluginWorkspace | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [name, setName] = useState<string | null>(null);
  const [draft, setDraft] = useState<string | null>(null);
  const [base, setBase] = useState<number | undefined>(undefined);
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [conflict, setConflict] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [leaveFile, setLeaveFile] = useState<string | null>(null);
  const [rev, setRev] = useState(0);
  const [cursor, setCursor] = useState<{ line: number; column: number } | null>(null);
  const [mode, setMode] = useState<"code" | "preview" | "role">("code");
  const readRef = useRef<(() => string) | null>(null);

  const load = () => {
    setLoading(true);
    setLoadError(null);
    loadPluginFiles(plugin).then(
      (ws) => {
        setWorkspace(ws);
        setLoading(false);
        setName((cur) => {
          if (cur && ws.files.some((f) => f.name === cur)) return cur;
          return ws.files[0]?.name ?? null;
        });
      },
      (e) => {
        setLoadError(errorText(e));
        setLoading(false);
      },
    );
  };

  useEffect(() => {
    fileEditorEntry()?.preload();
    if (!dirty) load();
    // 只跟这颗插件走（跑起来才列得全网页文件）。会话列表每条推送都变，不在这里重读。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [plugin.path, plugin.running, reloads]);

  const picked = workspace?.files.find((f) => f.name === name) ?? null;
  const file = picked?.unread ? null : picked;
  useEffect(() => {
    if (!picked?.unread) return;
    let alive = true;
    setLoadError(null);
    readPluginFile(picked).then(
      (read) => alive && setWorkspace((ws) => ws && { ...ws, files: ws.files.map((f) => (f.name === read.name ? read : f)) }),
      (e) => alive && setLoadError(errorText(e)),
    );
    return () => {
      alive = false;
    };
  }, [picked]);

  useEffect(() => {
    setDraft(null);
    setDirty(false);
    setConflict(false);
    setSaveError(null);
    setBase(file?.modifiedMs);
    readRef.current = null;
    setCursor(null);
    setMode("code");
    onDirty(false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [file?.path, file?.modifiedMs, file?.text]);

  const mark = (read: () => string) => {
    readRef.current = read;
    const next = !!file && !file.binary && !file.truncated && read() !== file.text;
    setDirty(next);
    onDirty(next);
  };

  const textNow = () => (draft !== null ? draft : readRef.current ? readRef.current() : (file?.text ?? ""));

  const save = async (force = false) => {
    if (!workspace || !file || file.binary || file.truncated) return;
    const text = textNow();
    setSaving(true);
    setSaveError(null);
    try {
      const saved = await savePluginFile(file.path, text, force ? undefined : base);
      const next: PluginFile = { ...file, text, modifiedMs: saved.modifiedMs, truncated: false };
      setWorkspace({ ...workspace, files: workspace.files.map((f) => (f.name === file.name ? next : f)) });
      setBase(saved.modifiedMs);
      setDraft(text);
      setDirty(false);
      setConflict(false);
      onDirty(false);
    } catch (e) {
      if (isConflict(e)) setConflict(true);
      else setSaveError(errorText(e));
    } finally {
      setSaving(false);
    }
  };

  const grants = workspace ? declaredGrants(workspace.files) : { hooks: [], http: [] };
  const editor = fileEditorEntry();
  const editable = !readOnly && !!file && !file.binary && !file.truncated && canSavePluginFiles();
  const shown = draft ?? file?.text ?? "";

  const lang = file ? file.name.slice(file.name.lastIndexOf(".") + 1).toLowerCase() : "";
  const langLabel = LANGS[lang] ?? "";
  const appDir = workspace?.appDir ?? null;
  // App 的网页要它目录里别的文件、要 window.dock，单独一个 HTML 画不出来：看「界面」。
  const htmlFile = !!file && !file.binary && (lang === "html" || lang === "htm") && !(appDir && file.name.startsWith(appDir));
  const rhaiFile = !!file && !file.binary && lang === "rhai";
  const previewing = htmlFile && mode === "preview";
  const showingRole = rhaiFile && mode === "role";
  const showPreview = () => {
    const text = textNow();
    setDraft(text);
    setMode("preview");
  };
  const showRole = () => {
    const text = textNow();
    setDraft(text);
    setMode("role");
  };

  return (
    <div className="flex min-h-0 flex-1 overflow-hidden">
      <div className="thin-scroll flex w-[168px] shrink-0 flex-col gap-0.5 overflow-y-auto border-r border-line px-2 py-2">
        {loading && <Loading label="读取源码…" />}
        {loadError && <ErrorLine>{loadError}</ErrorLine>}

        {workspace?.files.map((f, i) => {
          const dir = appDir && f.name.startsWith(appDir) ? appDir : "";
          return (
            <Fragment key={f.name}>
              {dir && !workspace.files[i - 1]?.name.startsWith(dir) && <span className="px-2 pt-2 font-mono text-[11px] text-ink-4">{dir}</span>}
              <button
                type="button"
                title={f.name}
                onClick={() => {
                  if (f.name === name) return;
                  if (dirty) setLeaveFile(f.name);
                  else setName(f.name);
                }}
                className={`shrink-0 truncate rounded-md py-1 pr-2 text-left font-mono text-[12px] ${dir ? "pl-4" : "pl-2"} ${f.name === name ? "bg-[#0a84ff14] text-accent" : "text-ink-2 hover:bg-hover"}`}
              >
                {f.name.slice(dir.length)}
                {f.name === name && dirty ? " ·" : ""}
              </button>
            </Fragment>
          );
        })}
        {workspace && !workspace.appListed && <p className="px-2 pt-1 text-[11px] text-ink-4">{appDir} 里别的文件，插件跑起来才列得出。</p>}
        {workspace && workspace.files.length === 0 && !loading && <p className="px-1.5 text-[11.5px] text-ink-4">目录里没有 source.rhai、plugin.toml 或面板文件。</p>}
        {leaveFile && (
          <div className="mt-2 flex flex-col gap-1 px-1.5 text-[11px] text-ink-3">
            <span>这个文件还没保存。</span>
            <button
              type="button"
              className="text-left text-[#d70015]"
              onClick={() => {
                const next = leaveFile;
                setLeaveFile(null);
                setDirty(false);
                onDirty(false);
                setName(next);
              }}
            >
              丢掉修改
            </button>
            <button type="button" className="text-left text-ink-4" onClick={() => setLeaveFile(null)}>
              继续编辑
            </button>
          </div>
        )}
      </div>
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        {file && (
          <div className="flex h-10 shrink-0 items-center gap-2 border-b border-line-soft px-3">
            <span className="min-w-0 truncate font-mono text-[12px] text-ink-3">{file.name}</span>
            {langLabel && <span className="shrink-0 text-[11px] text-ink-4">{langLabel}</span>}
            {(htmlFile || rhaiFile) && (
              <div className="flex shrink-0 items-center rounded-lg bg-fill p-0.5">
                <button
                  type="button"
                  onClick={() => setMode("code")}
                  className={`rounded-md px-2 py-0.5 text-[11.5px] ${mode === "code" ? "bg-white font-medium text-ink shadow-[0px_1px_2px_rgba(0,0,0,0.08)]" : "text-ink-3"}`}
                >
                  源码
                </button>
                {htmlFile && (
                  <button
                    type="button"
                    onClick={showPreview}
                    className={`rounded-md px-2 py-0.5 text-[11.5px] ${mode === "preview" ? "bg-white font-medium text-ink shadow-[0px_1px_2px_rgba(0,0,0,0.08)]" : "text-ink-3"}`}
                  >
                    预览
                  </button>
                )}
                {rhaiFile && (
                  <button
                    type="button"
                    onClick={showRole}
                    className={`rounded-md px-2 py-0.5 text-[11.5px] ${mode === "role" ? "bg-white font-medium text-ink shadow-[0px_1px_2px_rgba(0,0,0,0.08)]" : "text-ink-3"}`}
                  >
                    作用
                  </button>
                )}
              </div>
            )}
            <span className="min-w-0 flex-1" />
            {cursor && mode === "code" && (
              <span className="shrink-0 font-mono text-[11px] text-ink-4" title="光标位置">
                {cursor.line}:{cursor.column}
              </span>
            )}
            {mode === "code" && !readOnly && <span className="hidden shrink-0 text-[11px] text-ink-5 sm:inline">⌘S 保存 · ⌘F 查找</span>}
            {readOnly && <span className="shrink-0 text-[11px] text-ink-4">只读</span>}
            {file.truncated && <span className="text-[11px] text-[#c93400]">文件超过接口能读的长度，这里不能保存</span>}
            {file.binary && <span className="text-[11px] text-ink-4">不是文本</span>}
            {!readOnly && !canSavePluginFiles() && !file.binary && <span className="text-[11px] text-ink-4">这版 Dock 不能从界面改文件</span>}
            {!readOnly && (
              <button type="button" disabled={!editable || !dirty || saving} onClick={() => void save(false)} className={smallButton}>
                {saving && <LoaderCircle size={11} className="animate-spin" />}
                保存
              </button>
            )}
            {plugin.enabled && (
              <button type="button" disabled={dirty || saving} onClick={onReload} className={smallButton} title={dirty ? "先保存，再按磁盘上的文件重新加载" : "按目录里最新的文件重新加载"}>
                <RotateCw size={11} />
                重新加载
              </button>
            )}
          </div>
        )}
        {conflict && (
          <div className="enter-fade flex shrink-0 items-center gap-2 border-b border-[#ffd60a66] bg-[#fff8e1] px-3 py-2 text-xs text-[#7a5c00]">
            <span className="min-w-0 flex-1">没保存：文件在你打开之后被改过。</span>
            <button
              type="button"
              onClick={() => {
                setRev((n) => n + 1);
                setDirty(false);
                onDirty(false);
                setConflict(false);
                load();
              }}
              className="shrink-0 rounded-md px-2 py-1 hover:bg-[#ffd60a33]"
            >
              放弃我的修改
            </button>
            <button type="button" onClick={() => void save(true)} className="shrink-0 rounded-md bg-[#7a5c00] px-2 py-1 font-medium text-white">
              覆盖保存
            </button>
          </div>
        )}
        {saveError && <div className="px-3 py-2 text-xs text-[#d70015]">{saveError}</div>}
        {(grants.hooks.length > 0 || grants.http.length > 0) && (
          <div className="flex shrink-0 flex-wrap gap-x-4 gap-y-1 border-b border-line-soft px-3 py-2 text-[11.5px] text-ink-3">
            {grants.hooks.length > 0 && <span>钩子 {grants.hooks.join("、")}</span>}
            {grants.http.length > 0 && <span>免确认出网 {grants.http.join("、")}</span>}
          </div>
        )}
        {file?.name === "plugin.toml" && !readOnly && (
          <p className="shrink-0 px-3 pt-2 text-[11.5px] text-ink-4">停用用上面的开关。在这里把 enabled 改成 false 再重新加载，加载会把它改回启用。</p>
        )}
        <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
          {previewing && <HtmlPreview html={shown} />}
          {showingRole && <PluginRole source={shown} />}
          {!previewing && !showingRole && file && !file.binary && editor && editable && (
            <editor.Editor
              key={`${file.path}:${rev}`}
              path={file.name}
              initial={shown}
              onChange={mark}
              onSave={() => void save(false)}
              onCursor={(row, column) => setCursor({ line: row, column })}
            />
          )}
          {!previewing && !showingRole && file && !file.binary && (!editor || !editable) && (
            <pre className="thin-scroll min-h-0 flex-1 overflow-auto px-4 py-3 font-mono text-[12.5px] leading-[21px] whitespace-pre-wrap text-ink">{file.text}</pre>
          )}
          {file?.image && (
            <div className="thin-scroll flex min-h-0 flex-1 overflow-auto p-6">
              <img src={file.image} alt={file.name} className="theme-keep m-auto max-w-full" />
            </div>
          )}
          {!picked && !loading && !loadError && (workspace?.files.length ?? 0) > 0 && <div className="px-4 py-6 text-[12.5px] text-ink-4">选左边一个文件。</div>}
        </div>
      </div>
    </div>
  );
}
