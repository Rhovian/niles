import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { connectionError, isReadableWorker, startProject, TAILNET_UNREACHABLE, incompatibleMessage, leadBase, workerBase, type Project, type Worker, type Session } from './api';
import { hostPrefix, qualified, useHosts, type Host, type HostState } from './hosts';
import { Navigation } from './Navigation';
import { Chat } from './Chat';
import { Notifications } from './push';
import { selectedSession } from './notification';
import { SignIn } from './SignIn';
import { Telemetry } from './Telemetry';

export const OPEN_LEAD_TIMEOUT_MS = 60_000;
const OPEN_LEAD_REFRESH_MS = 1_000;
type OpeningLead = { host: Host; project: string; start: boolean };

export function App({ signInError }: { signInError?: string }) {
  const menuButton = useRef<HTMLButtonElement>(null);
  const closeButton = useRef<HTMLButtonElement>(null);
  const [headerTarget, setHeaderTarget] = useState<HTMLElement | null>(null);
  const [menu, setMenu] = useState(false);
  const [help, setHelp] = useState(false);
  const [telemetry, setTelemetry] = useState(false);
  const { hosts, error, refresh, onStatus: hostStatus } = useHosts();
  const [active, setActive] = useState<string | null>(() => localStorage.getItem('niles.activeProject'));
  const [selected, setSelected] = useState<string | undefined>(selectedSession(window.location.hash));
  const [worker, setWorker] = useState<Worker & { host: Host; project: string; candidate?: string }>();
  const [target, setTarget] = useState<{ host: Host; id: string; project: string; label: string; candidate: string }>();
  const [opening, setOpening] = useState<OpeningLead>();
  const [openError, setOpenError] = useState<{ project: string; message: string }>();
  useEffect(() => {
    if (!menu) return;
    closeButton.current?.focus();
    const escape = (event: KeyboardEvent) => { if (event.key === 'Escape') setMenu(false); };
    window.addEventListener('keydown', escape);
    return () => { window.removeEventListener('keydown', escape); menuButton.current?.focus(); };
  }, [menu]);
  useEffect(() => {
    const select = () => { setWorker(undefined); setTarget(undefined); setSelected(selectedSession(window.location.hash)); setHelp(false); setTelemetry(false); setMenu(false); };
    window.addEventListener('hashchange', select);
    return () => window.removeEventListener('hashchange', select);
  }, []);
  const items = hosts.flatMap(host => host.state === 'ready' ? host.sessions.map(session => ({ host, session })) : []);
  const leadError = openError && openError.project === active && !selected ? openError.message : undefined;
  const current = items.find(({ host, session }) => selected
    ? qualified(host, session.id) === selected : qualified(host, session.project) === active);
  const currentHost = hosts.find(host => host.id === current?.host.id);
  const currentCandidate = currentHost?.state === 'ready'
    ? currentHost.projects.find(project => project.name === current?.session.project)?.session_target
    : undefined;
  useEffect(() => {
    if (current && leadError) setOpenError(undefined);
  }, [current, leadError]);
  const openingReady = opening && items.some(({ host, session }) => host.id === opening.host.id && session.project === opening.project);
  useEffect(() => {
    if (!opening) return;
    if (openingReady) { setOpening(undefined); return; }
    const { host, project } = opening;
    const controller = new AbortController();
    const fail = (message: string) => {
      setOpenError({ project: qualified(host, project), message });
      setOpening(undefined);
    };
    const timeout = setTimeout(() => fail(`The lead for ${project} did not become available. Check the project at the desk and try again.`), OPEN_LEAD_TIMEOUT_MS);
    if (opening.start) {
      void startProject(project, hostPrefix(host), controller.signal).catch(cause => {
        if (!controller.signal.aborted) fail(`Could not start ${project}. ${connectionError(cause)}`);
      });
    }
    refresh(host.id);
    const timer = setInterval(() => refresh(host.id), OPEN_LEAD_REFRESH_MS);
    return () => { controller.abort(); clearInterval(timer); clearTimeout(timeout); };
  }, [opening, openingReady, refresh]);
  const currentHostId = current?.host.id;
  const onStatus = useCallback((status: Session) => {
    if (currentHostId !== undefined) hostStatus(currentHostId, status);
  }, [currentHostId, hostStatus]);
  const openProject = (host: Host, project: string, member?: Worker, candidate?: string) => {
    setTelemetry(false);
    setOpenError(undefined);
    const name = qualified(host, project);
    setWorker(member ? { ...member, host, project, candidate } : undefined);
    setTarget(undefined);
    setActive(name); localStorage.setItem('niles.activeProject', name);
    window.history.replaceState(null, '', window.location.pathname + window.location.search);
    setSelected(undefined); setMenu(false); setHelp(false);
  };
  const hasLead = (host: Host, project: Project) => !project.target_unavailable && project.state !== 'not running' && project.state !== 'missing' &&
    items.some(item => item.host.id === host.id && item.session.project === project.name);
  const openLead = (host: Extract<HostState, { state: 'ready' }>, project: Project) => {
    if (hasLead(host, project)) return openProject(host, project.name);
    if (opening) return;
    openProject(host, project.name);
    const start = project.state === 'not running' && !project.target_unavailable;
    if (start || (project.state !== 'missing' && !project.target_unavailable && !project.session_error)) {
      setOpening({ host, project: project.name, start });
    } else setOpenError({
      project: qualified(host, project.name),
      message: project.state === 'missing' ? `The project directory for ${project.name} is missing.`
        : `The lead chat for ${project.name} is unavailable. ${project.session_error ?? ''}`,
    });
  };
  useEffect(() => {
    if (!selected) return;
    if (current) return openProject(current.host, current.session.project);
    for (const host of hosts) {
      if (host.state !== 'ready') continue;
      for (const project of host.projects) {
        const member = project.workers.filter(isReadableWorker).find(item =>
          qualified(host, `${project.name}/${item.id}/${item.generation}`) === selected);
        if (member) return openProject(host, project.name, member, project.session_target);
      }
    }
  }, [hosts, selected]);
  const workerHost = hosts.find(host => host.id === worker?.host.id);
  const member = worker && workerHost?.state === 'ready'
    ? workerHost.projects.find(project => project.name === worker.project)?.workers
      .filter(isReadableWorker).find(item => item.id === worker.id && item.generation === worker.generation) ?? worker
    : undefined;
  const compatible = hosts.some(host => host.state === 'ready');
  const loaded = hosts.some(host => host.state !== 'loading');
  return <div class="app">
    <header class="toolbar"><button ref={menuButton} aria-label={menu ? 'Close menu' : 'Open menu'} aria-expanded={menu}
      aria-controls="project-menu" onClick={() => setMenu(!menu)}>☰</button>
      <div class="pane-heading" ref={setHeaderTarget}>{(telemetry || help || (!target && !current && (!worker || workerHost?.state !== 'ready'))) && <h1>{telemetry ? 'Telemetry' : help ? 'Help' : 'Niles'}</h1>}</div>
      <img class="brand" src="/icon-32.png" alt="Niles" width="32" height="32" /></header>
    {menu && <aside id="project-menu">
      <header><h2>Projects</h2><button ref={closeButton} onClick={() => setMenu(false)}>Close sidebar</button></header>
      {compatible && <Notifications hosts={hosts} />}
      {hosts.map(host => <section key={host.id} aria-label={host.name}>
        {host.id && <h3>{host.name}</h3>}
        {host.state === 'ready' ? <Navigation prefix={hostPrefix(host)} projects={host.projects}
          selectedCandidate={target && target.host.id === host.id ? { project: target.project, id: target.candidate } : undefined}
          selected={host.projects.find(project => qualified(host, project.name) === active)?.name}
          opening={opening && { project: opening.host.id === host.id ? opening.project : undefined,
            hasLead: project => hasLead(host, project) }} refresh={refresh} openProject={project => openLead(host, project)}
          openCandidate={(project, candidate) => {
            openProject(host, project.name);
            setTarget({ host, project: project.name, id: `${project.name}:target:${candidate.id}`, label: candidate.label, candidate: candidate.id });
          }}
          openWorker={(project, member, candidate) => openProject(host, project.name, member, candidate)} /> :
          host.state === 'loading' ? <p>Connecting…</p> : null}
        {host.state === 'ready' && host.projects.length === 0 && <p class="empty">No registered projects.</p>}
      </section>)}
      <button onClick={() => { setTelemetry(true); setHelp(false); setMenu(false); }}>Telemetry</button>
      <button onClick={() => { setHelp(true); setTelemetry(false); setMenu(false); }}>Help</button>
    </aside>}
    {menu && <button class="scrim" aria-label="Dismiss menu" onClick={() => setMenu(false)} />}
    {!telemetry && hosts.some(host => host.state === 'unreachable') && <p class="banner" role="alert">{TAILNET_UNREACHABLE}</p>}
    {(error || signInError) && <p class="banner" role="alert">{error || signInError}</p>}
    {hosts.map(host => host.state === 'sign-in' ? <SignIn key={host.id} name={host.name} prefix={hostPrefix(host)} settings={host} /> :
      host.state === 'incompatible' ? <p key={host.id} class="banner" role="alert">{host.name}: {incompatibleMessage(host.version)}</p> :
      host.state === 'error' ? <p key={host.id} class="banner" role="alert">{host.name}: {host.error}</p> :
      host.state === 'asleep' ? <p key={host.id} class="banner" role="alert">{host.name}: Asleep or unreachable.</p> : null)}
    {telemetry ? <Telemetry /> : help ? <main class="empty"><p>Expand a project and choose <strong>Open … lead chat</strong>. With operate access, this starts a stopped project’s saved default lead. Expand a worker row to open its chat. Stop and Close ask for confirmation. Workers are grouped by skill. Lost means their recorded window is gone.</p>
      <a href="https://github.com/Rhovian/niles/blob/main/docs/remote.md" target="_blank" rel="noopener noreferrer">Remote setup guide</a></main> :
      target ? <Chat key={qualified(target.host, target.id)} base={leadBase(target.id, hostPrefix(target.host))} id={target.id} title={target.project} subtitle={target.label} headerTarget={headerTarget} /> :
      worker && member ? <Chat key={workerBase(worker.project, worker, hostPrefix(worker.host))} base={workerBase(worker.project, worker, hostPrefix(worker.host))} candidate={worker.candidate} id={`${worker.project}/${worker.id}/${worker.generation}`} title={worker.id} pane={`${member.skill} · ${worker.id}`} subtitle={member.model ?? ''} headerTarget={headerTarget} /> :
      current ? <Chat key={JSON.stringify([qualified(current.host, current.session.id), currentCandidate])} base={leadBase(current.session.id, hostPrefix(current.host))} candidate={currentCandidate} id={current.session.id} title={current.session.project} pane={current.session.agent.entry_skill} subtitle={current.session.agent.model ?? current.session.agent.family} headerTarget={headerTarget} working={!current.session.waiting} onStatus={onStatus} /> :
      <main class="empty welcome"><img src="/icon-192.png" alt="Niles logo" width="192" height="192" />
        {opening && qualified(opening.host, opening.project) === active && !selected ? <p role="status">Opening {opening.project} lead chat…</p> :
        leadError ? <p role="alert">{leadError}</p> :
        <p>{hosts.some(host => host.state === 'incompatible') && !compatible ? 'Install the matching web release to continue.' :
          !loaded && !error ? 'Connecting…' : active || selected ? 'This project’s lead is not running. Open projects on the sidebar.' : 'Open projects on the sidebar.'}</p>}</main>}
  </div>;
}
