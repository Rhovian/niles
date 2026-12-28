import { type Project, type Worker, isReadableWorker, stopProject, closeWorker } from './api';
import { useState } from 'preact/hooks';

const stateGlyphs = { working: '●', starting: '◌', idle: '○', waiting: '⚠', live: '●' } as const;
function StateIcon({ state = 'live', id }: { state?: keyof typeof stateGlyphs; id?: string }) {
  return <span id={id} class={`agent-state state-${state}`} role="img" aria-label={state} title={state}><span aria-hidden="true">{stateGlyphs[state]}</span><span class="sr-only">{state}</span></span>;
}
const liveStates = new Set<Project['state']>(['running', 'starting', 'waiting']);
export function Navigation({ projects, selected, selectedCandidate, openProject, openCandidate, openWorker, refresh, opening, prefix = '' }: {
  prefix?: string; projects: Project[]; selected?: string; selectedCandidate?: { project: string; id: string }; openProject: (project: Project) => void; openCandidate: (project: Project, candidate: NonNullable<Project['session_candidates']>[number]) => void; openWorker: (project: Project, worker: Worker, candidate?: string) => void; refresh: () => void;
  opening?: { project?: string; hasLead: (project: Project) => boolean };
}) {
  const [expanded, setExpanded] = useState<string>();
  const [expandedWorker, setExpandedWorker] = useState<string>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  async function act(action: () => Promise<void>) {
    setPending(true); setError('');
    try { await action(); refresh(); }
    catch (cause) { setError(String(cause)); }
    finally { setPending(false); }
  }
  return <nav aria-label="Projects">
    {error && <p class="banner" role="alert">{error}</p>}
    {projects.map(project => {
    const candidate = selectedCandidate && selectedCandidate.project === project.name ? selectedCandidate.id : project.session_target;
    const canStop = !pending && project.workers.every(isReadableWorker);
    const workerBlocked = Boolean(project.session_candidates?.length && !candidate);
    return <section key={project.name}>
      <button aria-label={project.name}
        aria-describedby={liveStates.has(project.state) ? `live-${encodeURIComponent(JSON.stringify([prefix, project.name]))}` : undefined}
        class={`session ${selected === project.name ? 'selected' : ''}`}
        aria-expanded={expanded === project.name} aria-controls={`project-${encodeURIComponent(JSON.stringify([prefix, project.name]))}`}
        onClick={() => { setExpanded(expanded === project.name ? undefined : project.name); setExpandedWorker(undefined); }}>
        <span aria-hidden="true">{expanded === project.name ? '▾' : '▸'}</span><strong>{project.name}</strong>
        {liveStates.has(project.state) && <span class="badge project-live" id={`live-${encodeURIComponent(JSON.stringify([prefix, project.name]))}`}><StateIcon state={project.lead_state} /></span>}
      </button>
      {expanded === project.name && <div class="project-details" id={`project-${encodeURIComponent(JSON.stringify([prefix, project.name]))}`}>
        {project.session_error && <p role="alert">Lead: {project.session_error}</p>}
        {!liveStates.has(project.state) && <p class="badge">{project.target_unavailable ? 'unavailable' : project.state}</p>}
        {project.session_candidates?.length ? project.session_candidates.map(candidate => <div key={candidate.id}>
          <button onClick={() => openCandidate(project, candidate)}>Open {candidate.label}</button>
          <button disabled={!canStop} onClick={() => {
            if (window.confirm(`Stop ${project.name} on ${candidate.label}?`)) void act(() => stopProject(project, prefix, candidate.id));
          }}>Stop {candidate.label}</button>
        </div>) : <button disabled={pending || Boolean(opening && !opening.hasLead(project))} onClick={() => openProject(project)}>Open {project.name} lead chat</button>}
        {liveStates.has(project.state) && <button disabled={!canStop || opening?.project === project.name} onClick={() => {
          if (window.confirm(`Stop ${project.name}?`)) void act(() => stopProject(project, prefix, project.session_target));
        }}>Stop {project.name}</button>}
        {project.workers.map(worker => 'error' in worker && <p key={worker.id} role="alert">{worker.id}: {worker.error}. Check locally before stopping the project.</p>)}
        {[...new Set(project.workers.filter(isReadableWorker).map(worker => worker.skill))].sort().map(skill => {
          const workers = project.workers.filter(isReadableWorker).filter(worker => worker.skill === skill);
          return workers.length > 0 && <details key={skill} open>
            <summary>{skill}</summary><ul class="workers">{workers.map(worker => {
              const panelId = `worker-${encodeURIComponent(JSON.stringify([prefix, project.name, worker.id, worker.generation, candidate]))}`;
              const workerExpanded = expandedWorker === panelId;
              return <li key={panelId}>
                <button class="session" aria-label={worker.id} aria-describedby={`${panelId}-skill${!worker.lost && worker.state ? ` ${panelId}-state` : ''}`}
                  aria-expanded={workerExpanded} aria-controls={panelId}
                  onClick={() => setExpandedWorker(workerExpanded ? undefined : panelId)}>
                  <span aria-hidden="true">{workerExpanded ? '▾' : '▸'}</span>{worker.id}
                  <span class="badge" id={`${panelId}-skill`}>{skill}{worker.lost ? ' · Lost' : ''}</span>
                  {!worker.lost && worker.state && <StateIcon id={`${panelId}-state`} state={worker.state} />}
                </button>
                {workerExpanded && <div class="worker-actions" id={panelId}>
                  <button disabled={workerBlocked} onClick={() => openWorker(project, worker, candidate)}>Open {worker.id} chat</button>
                  <button disabled={pending || workerBlocked} onClick={() => {
                    if (window.confirm(`Close ${worker.id}?`)) void act(() => closeWorker(project.name, worker, prefix, candidate));
                  }}>Close {worker.id}</button>
                </div>}
              </li>;
            })}</ul>
          </details>;
        })}
      </div>}
    </section>;})}
  </nav>;
}
