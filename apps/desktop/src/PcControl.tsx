import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useI18n } from "./i18n";
import { ErrorActions } from "./diagnostics";
import { Select } from "./Select";

type PcSession = { id: number; kind: string; target: string; status: string; summary: string; created_at_unix_ms: number; updated_at_unix_ms: number };
type PcAudit = { id: number; session_id: number | null; action: string; target: string | null; status: string; detail: string | null; created_at_unix_ms: number };
type PcOverview = { permission_mode: string; domains: string[]; apps: string[]; sessions: PcSession[]; audit: PcAudit[]; pending_count: number };
type PcElement = { ref: string; role: string; name: string; value?: string; enabled: boolean; automation_id?: string; masked?: boolean };
type PcObservation = { kind: string; summary: { url?: string; title?: string; exe?: string }; text: string; elements: PcElement[]; blocked_requests?: number; manual_control_detected?: boolean };
type PcActionResult = { status: string; approval_id: string | null; message: string; result: unknown };

const statusKey = (status: string) => `pc.status.${status}`;

export function PcControl() {
  const { t, localeTag } = useI18n();
  const [overview, setOverview] = useState<PcOverview | null>(null);
  const [domainInput, setDomainInput] = useState("");
  const [appInput, setAppInput] = useState("");
  const [kind, setKind] = useState("browser");
  const [startUrl, setStartUrl] = useState("");
  const [targetApp, setTargetApp] = useState("");
  const [activeId, setActiveId] = useState<number | null>(null);
  const [observation, setObservation] = useState<PcObservation | null>(null);
  const [selectedRef, setSelectedRef] = useState("");
  const [actionKind, setActionKind] = useState("click");
  const [actionValue, setActionValue] = useState("");
  const [expectedText, setExpectedText] = useState("");
  const [pending, setPending] = useState<PcActionResult | null>(null);
  const [lastResult, setLastResult] = useState<PcActionResult | null>(null);
  const [waitText, setWaitText] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const active = overview?.sessions.find((session) => session.id === activeId && session.status === "active") ?? null;
  const actionOptions = useMemo(() => active?.kind === "windows"
    ? [{ value: "focus", label: t("pc.action.focus") }, { value: "invoke", label: t("pc.action.invoke") }, { value: "set_text", label: t("pc.action.setText") }]
    : [{ value: "navigate", label: t("pc.action.navigate") }, { value: "click", label: t("pc.action.click") }, { value: "fill", label: t("pc.action.fill") }, { value: "press_key", label: t("pc.action.pressKey") }], [active?.kind, t]);

  const refresh = useCallback(async () => {
    try {
      const next = await invoke<PcOverview>("p6_overview");
      setOverview(next);
      if (!targetApp && next.apps.length) setTargetApp(next.apps[0]);
      if (!activeId) {
        const live = next.sessions.find((session) => session.status === "active");
        if (live) setActiveId(live.id);
      }
      if (activeId && !next.sessions.some((session) => session.id === activeId && session.status === "active")) {
        setActiveId(null);
        setObservation(null);
        setPending(null);
      }
    } catch (reason) { setError(String(reason)); }
  }, [activeId, targetApp]);

  useEffect(() => { void refresh(); }, []); // Initial snapshot when the advanced view opens.

  useEffect(() => {
    if (!actionOptions.some((option) => option.value === actionKind)) setActionKind(actionOptions[0]?.value ?? "click");
  }, [actionOptions, actionKind]);

  async function run(label: string, operation: () => Promise<void>) {
    setBusy(label); setError(null);
    try { await operation(); } catch (reason) { setError(String(reason)); }
    finally { setBusy(null); await refresh(); }
  }

  async function addDomain() {
    const value = domainInput.trim(); if (!value) return;
    await run("domain", async () => { await invoke("p6_add_domain", { value }); setDomainInput(""); });
  }

  async function addApp() {
    const value = appInput.trim(); if (!value) return;
    await run("app", async () => { await invoke("p6_add_app", { value }); setAppInput(""); });
  }

  async function openSession() {
    await run("open", async () => {
      const session = await invoke<PcSession>("p6_open_session", { input: { kind, target: kind === "windows" ? targetApp : null, start_url: kind === "browser" ? startUrl.trim() || null : null } });
      setActiveId(session.id); setObservation(null); setPending(null); setLastResult(null); setSelectedRef("");
    });
  }

  async function observe() {
    if (!activeId) return;
    await run("observe", async () => {
      const next = await invoke<PcObservation>("p6_observe", { sessionId: activeId });
      setObservation(next);
      if (!next.elements.some((element) => element.ref === selectedRef)) setSelectedRef(next.elements[0]?.ref ?? "");
    });
  }

  async function propose() {
    if (!activeId) return;
    await run("propose", async () => {
      const result = await invoke<PcActionResult>("p6_propose_action", { input: { session_id: activeId, action: actionKind, target: actionKind === "navigate" ? null : selectedRef || null, value: actionValue || null, expected_text: expectedText || null } });
      setPending(result.status === "confirmation_required" ? result : null); setLastResult(result);
    });
  }

  async function confirm(approve: boolean) {
    if (!pending?.approval_id) return;
    await run("confirm", async () => {
      const result = await invoke<PcActionResult>("p6_confirm_action", { approvalId: pending.approval_id, approve });
      setLastResult(result); setPending(null);
      if (approve && activeId) {
        try { setObservation(await invoke<PcObservation>("p6_observe", { sessionId: activeId })); } catch { /* The action result remains visible if re-observation is unavailable. */ }
      }
    });
  }

  async function wait() {
    if (!activeId || !waitText.trim()) return;
    await run("wait", async () => {
      const result = await invoke<{ found: boolean; detail: string }>("p6_wait_text", { sessionId: activeId, text: waitText.trim(), timeoutMs: 5000 });
      setLastResult({ status: result.found ? "completed" : "timeout", approval_id: null, message: result.detail, result });
    });
  }

  async function closeSession(sessionId: number) {
    await run("close", async () => { await invoke("p6_close_session", { sessionId }); setActiveId(null); setObservation(null); setPending(null); });
  }

  async function panic() {
    await run("panic", async () => { await invoke<number>("p6_panic_stop"); setActiveId(null); setObservation(null); setPending(null); });
  }

  const needsTarget = actionKind !== "navigate";
  const needsValue = ["navigate", "fill", "set_text", "press_key"].includes(actionKind);
  const elementOptions = observation?.elements.map((element) => ({ value: element.ref, label: `${element.ref} · ${element.role} · ${element.name || element.automation_id || "—"}` })) ?? [];

  return (
    <section className="pc-control">
      <div className="section-heading"><div><h2>{t("pc.title")}</h2><p>{t("pc.subtitle")}</p></div><span className="badge local">{t("pc.localOnly")}</span></div>
      {error ? <div className="notice error" role="alert">{error}<ErrorActions seed={{ code: "pc_control.error", message: error, component: "pc-control", task_stage: "pc-control" }} /></div> : null}
      <div className="pc-grid">
        <div className="panel">
          <h2>{t("pc.domainsTitle")}</h2><p>{t("pc.domainsHint")}</p>
          <div className="pc-inline"><input value={domainInput} onChange={(event) => setDomainInput(event.target.value)} placeholder={t("pc.domainPlaceholder")} aria-label={t("pc.domainPlaceholder")} /><button type="button" onClick={() => void addDomain()} disabled={busy !== null || !domainInput.trim()}>{t("pc.add")}</button></div>
          <div className="pc-allowlist">{overview?.domains.map((domain) => <span key={domain} className="badge"><bdi>{domain}</bdi><button type="button" aria-label={t("pc.remove", { value: domain })} onClick={() => void run("domain-remove", async () => invoke("p6_remove_domain", { value: domain }))}>×</button></span>)}</div>
          <h3>{t("pc.appsTitle")}</h3><p>{t("pc.appsHint")}</p>
          <div className="pc-inline"><input value={appInput} onChange={(event) => setAppInput(event.target.value)} placeholder={t("pc.appPlaceholder")} aria-label={t("pc.appPlaceholder")} /><button type="button" onClick={() => void addApp()} disabled={busy !== null || !appInput.trim()}>{t("pc.add")}</button></div>
          <div className="pc-allowlist">{overview?.apps.map((app) => <span key={app} className="badge"><bdi>{app}</bdi><button type="button" aria-label={t("pc.remove", { value: app })} onClick={() => void run("app-remove", async () => invoke("p6_remove_app", { value: app }))}>×</button></span>)}</div>
        </div>
        <div className="panel">
          <h2>{t("pc.sessionTitle")}</h2><p>{t("pc.sessionHint")}</p>
          <div className="settings-grid">
            <label>{t("pc.kind")}<Select value={kind} onChange={setKind} options={[{ value: "browser", label: t("pc.kind.browser") }, { value: "windows", label: t("pc.kind.windows") }]} /></label>
            {kind === "browser" ? <label>{t("pc.startUrl")}<input value={startUrl} onChange={(event) => setStartUrl(event.target.value)} placeholder={t("pc.startUrlPlaceholder")} /></label> : <label>{t("pc.targetApp")}<Select value={targetApp} onChange={setTargetApp} options={overview?.apps.map((app) => ({ value: app, label: app })) ?? []} placeholder={t("pc.noApps")} /></label>}
          </div>
          <div className="form-actions"><button type="button" className="primary" onClick={() => void openSession()} disabled={busy !== null || (kind === "windows" && !targetApp)}>{busy === "open" ? t("pc.opening") : t("pc.open")}</button><button type="button" className="danger" onClick={() => void panic()} disabled={busy !== null || !overview?.sessions.some((session) => session.status === "active")}>{t("pc.panic")}</button></div>
          <p className="pc-hint">{t("pc.policy", { mode: overview?.permission_mode ?? "confirm" })}</p>
          <div className="pc-sessions">{(overview?.sessions ?? []).map((session) => <button type="button" key={session.id} className={`pc-session ${activeId === session.id ? "active" : ""}`} onClick={() => { setActiveId(session.status === "active" ? session.id : null); setObservation(null); setPending(null); setSelectedRef(""); }}><span>#{session.id} · {session.kind === "browser" ? t("pc.kind.browser") : t("pc.kind.windows")}</span><strong title={session.summary}>{session.summary || session.target}</strong><em>{t(statusKey(session.status))}</em></button>)}</div>
        </div>
      </div>

      <div className="panel">
        <div className="section-heading"><div><h2>{t("pc.elementsTitle")}</h2><p>{active ? `${t("pc.activeSession")} #${active.id} · ${active.summary}` : t("pc.noSession")}</p></div><div className="form-actions"><button type="button" onClick={() => void observe()} disabled={!active || busy !== null}>{busy === "observe" ? t("pc.observing") : t("pc.observe")}</button><button type="button" onClick={() => active && void closeSession(active.id)} disabled={!active || busy !== null}>{t("pc.close")}</button></div></div>
        {observation?.manual_control_detected ? <div className="notice error" role="status">{t("pc.manualDetected")}</div> : null}
        {observation ? <div className="pc-observation">
          <div className="pc-meta"><span><bdi>{observation.summary.url ?? observation.summary.exe ?? ""}</bdi></span><span>{observation.summary.title ?? ""}</span>{typeof observation.blocked_requests === "number" ? <span className="badge">{t("pc.blocked", { count: observation.blocked_requests })}</span> : null}</div>
          <div className="pc-elements">{observation.elements.length ? observation.elements.map((element) => <button type="button" key={element.ref} className={selectedRef === element.ref ? "active" : ""} onClick={() => setSelectedRef(element.ref)}><code>{element.ref}</code><strong>{element.name || element.automation_id || element.role}</strong><span>{element.role}{element.masked ? ` · ${t("pc.masked")}` : ""}</span></button>) : <p>{t("pc.noElements")}</p>}</div>
          <details><summary>{t("pc.pageText")}</summary><pre>{observation.text || "—"}</pre></details>
        </div> : <p className="pc-empty">{t("pc.observeFirst")}</p>}
      </div>

      <div className="panel">
        <h2>{t("pc.actionTitle")}</h2><p>{t("pc.actionHint")}</p>
        <div className="settings-grid">
          <label>{t("pc.action")}<Select value={actionKind} onChange={setActionKind} options={actionOptions} disabled={!active} /></label>
          {needsTarget ? <label>{t("pc.selected")}<Select value={selectedRef} onChange={setSelectedRef} options={elementOptions} placeholder={t("pc.noElements")} disabled={!active || elementOptions.length === 0} /></label> : null}
          {needsValue ? <label>{actionKind === "navigate" ? t("pc.url") : actionKind === "press_key" ? t("pc.key") : t("pc.value")}<input type={actionKind === "fill" || actionKind === "set_text" ? "text" : "url"} value={actionValue} onChange={(event) => setActionValue(event.target.value)} placeholder={actionKind === "navigate" ? "https://example.com/" : actionKind === "press_key" ? "Enter" : t("pc.valuePlaceholder")} autoComplete="off" /></label> : null}
          <label>{t("pc.expected")}<input value={expectedText} onChange={(event) => setExpectedText(event.target.value)} placeholder={t("pc.expectedPlaceholder")} /></label>
        </div>
        <div className="form-actions"><button type="button" className="primary" onClick={() => void propose()} disabled={!active || busy !== null || (needsTarget && !selectedRef) || (needsValue && !actionValue.trim())}>{t("pc.propose")}</button></div>
        {pending?.approval_id ? <div className="confirm-box" role="alert"><strong>{pending.message}</strong><p>{t("pc.confirmNote")}</p><div className="form-actions"><button type="button" className="primary" onClick={() => void confirm(true)} disabled={busy !== null}>{t("pc.confirm")}</button><button type="button" className="danger" onClick={() => void confirm(false)} disabled={busy !== null}>{t("pc.reject")}</button></div></div> : null}
        {lastResult && !pending ? <div className={`pc-result ${lastResult.status}`} role="status"><strong>{t(statusKey(lastResult.status))}</strong><span>{lastResult.message}</span></div> : null}
      </div>

      <div className="pc-grid">
        <div className="panel"><h2>{t("pc.waitTitle")}</h2><p>{t("pc.waitHint")}</p><div className="pc-inline"><input value={waitText} onChange={(event) => setWaitText(event.target.value)} placeholder={t("pc.waitPlaceholder")} aria-label={t("pc.waitPlaceholder")} /><button type="button" onClick={() => void wait()} disabled={!active || busy !== null || !waitText.trim()}>{busy === "wait" ? t("pc.waiting") : t("pc.wait")}</button></div></div>
        <div className="panel"><h2>{t("pc.auditTitle")}</h2><div className="audit-list">{overview?.audit.length ? overview.audit.slice(0, 12).map((item) => <div key={item.id}><span>{new Date(item.created_at_unix_ms).toLocaleTimeString(localeTag)}</span><strong>{item.action}</strong><code>{item.status}</code>{item.target ? <bdi>{item.target}</bdi> : null}</div>) : <p>{t("pc.auditEmpty")}</p>}</div></div>
      </div>
    </section>
  );
}
