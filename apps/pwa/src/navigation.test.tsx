import { Stream, deferred, json, openMenu, serveLocal } from './test-utils';
import { beforeEach, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { App, OPEN_LEAD_TIMEOUT_MS } from './App';
import { Navigation } from './Navigation';
import { projects, type Project, type Session } from './api';

const nav = '00000000-0000-4000-8000-000000000001';
const review = '00000000-0000-4000-8000-000000000002';
const registered: Project[] = [
  { name: 'demo', state: 'waiting', lead_state: 'waiting', workers: [
    { id: 'broken', error: 'worker metadata is unreadable' },
    { id: 'nav', generation: nav, skill: 'worker', lost: false, state: 'working', model: 'gpt-6.1' }, { id: 'review', generation: review, skill: 'reviewer', lost: true },
    { id: 'audit', generation: '00000000-0000-4000-8000-000000000003', skill: 'codex-trim', lost: false, state: 'idle' }, { id: 'lookup', generation: '00000000-0000-4000-8000-000000000004', skill: 'solo', lost: false, state: 'starting' },
    { id: 'plan', generation: '00000000-0000-4000-8000-000000000005', skill: 'custom-style', lost: false },
  ] },
  { name: 'offline', state: 'not running', session_error: 'session metadata is unreadable', workers: [] },
  { name: 'missing', state: 'missing', workers: [] },
];
let leads: Session[] = [{ id: 'demo:one', project: 'demo', agent: { family: 'codex', entry_skill: 'lead' }, waiting: true, worker_count: 5 }];

const expandProject = (name: string) => {
  const button = screen.getByRole('button', { name, exact: true });
  if (button.getAttribute('aria-expanded') !== 'true') fireEvent.click(button);
};
beforeEach(() => {
  registered[0].lead_state = 'waiting';
  leads = [{ id: 'demo:one', project: 'demo', agent: { family: 'codex', entry_skill: 'lead' }, waiting: true, worker_count: 5 }];
  serveLocal({ projects: registered, sessions: async () => json({ api_version: 2, sessions: leads }) });
});
it('shows the logo without auto-selecting a live project and opens the explorer menu', async () => {
  render(<App />);
  await screen.findByText('Open projects on the sidebar.');
  expect(screen.getByAltText('Niles logo')).toBeDefined();
  expect(Stream.urls).toEqual([]);
  expect(screen.queryByRole('navigation')).toBeNull();
  openMenu();
  const menu = screen.getByRole('navigation', { name: 'Projects' });
  expect(screen.queryByRole('button', { name: 'Stop demo' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Start offline' })).toBeNull();
  expect(menu.querySelectorAll('details')).toHaveLength(0);
  expandProject('demo');
  expect(screen.getByRole('alert').textContent).toContain('broken: worker metadata is unreadable');
  expect(screen.getByRole('button', { name: 'Stop demo' }).hasAttribute('disabled')).toBe(true);
  for (const text of ['demo', 'offline', 'nav', 'review', 'audit', 'lookup', 'plan', 'Lost']) expect(menu.textContent).toContain(text);
  expect([...menu.querySelectorAll('summary')].map(item => item.textContent)).toEqual(['codex-trim', 'custom-style', 'reviewer', 'solo', 'worker']);
  expect(menu.querySelectorAll('details')).toHaveLength(5);
  for (const [name, state, glyph] of [['demo', 'waiting', '⚠'], ['nav', 'working', '●'], ['audit', 'idle', '○'], ['lookup', 'starting', '◌']]) {
    const icon = screen.getByRole('button', { name }).querySelector('[role="img"]')!;
    expect([icon.getAttribute('aria-label'), icon.getAttribute('title'), icon.querySelector('[aria-hidden]')?.textContent]).toEqual([state, state, glyph]);
    expect(icon.classList.contains(`state-${state}`)).toBe(true);
  }
  for (const state of ['starting', 'working'] as const) {
    registered[0].lead_state = state;
    fireEvent(window, new Event('focus'));
    await screen.findByRole('button', { name: 'demo', description: state });
  }
  expect(menu.querySelector('.project-details > .badge')).toBeNull();
  expect(screen.queryByText('Config')).toBeNull();
  expect(screen.getByRole('button', { name: 'Telemetry', exact: true })).toBeDefined();
  expect(screen.getByRole('button', { name: 'nav', exact: true })).toBeDefined();
  expandProject('offline');
  expect(screen.getByRole('alert').textContent).toBe('Lead: session metadata is unreadable');
  fireEvent.click(screen.getByRole('button', { name: 'Help' }));
  expect(screen.getByRole('heading', { name: 'Help' })).toBeDefined();
  expect(screen.queryByRole('navigation')).toBeNull();
});
it.each(['not running', 'starting'] as const)('opens an initially %s lead when its chat is ready', async state => {
  const timers = vi.spyOn(globalThis, 'setTimeout');
  const session = leads[0];
  const project: Project = { name: session.project, state, workers: [] };
  const fetcher = serveLocal({ projects: [project], sessions: async () => json({ api_version: 2, sessions: leads }) });
  const original = fetcher.getMockImplementation()!;
  const launch = deferred<Response>();
  fetcher.mockImplementation((url, options) => options?.method === 'PUT' ? launch.promise : original(url, options));
  leads = [];
  localStorage.setItem('niles.activeProject', 'demo');
  render(<App />); openMenu();
  fireEvent.click(await screen.findByRole('button', { name: 'demo', exact: true }));
  fireEvent(window, new Event('focus'));
  const starts = () => fetcher.mock.calls.filter(([, options]) => options?.method === 'PUT').map(([url]) => url);
  expect(starts()).toEqual([]);
  const open = screen.getByRole('button', { name: 'Open demo lead chat' });
  fireEvent.click(open); fireEvent.click(open);
  expect((await screen.findByRole('status')).textContent).toContain('Opening demo lead chat');
  await waitFor(() => expect(starts()).toEqual(state === 'not running' ? ['/api/projects/demo/session'] : []));
  if (state === 'not running') {
    launch.resolve(new Response(null));
  } else {
    const timeout = timers.mock.calls.find(([, delay]) => delay === OPEN_LEAD_TIMEOUT_MS)![0];
    await act(async () => { if (typeof timeout === 'function') timeout(); });
    await screen.findByText(/did not become available/);
  }
  expect(Stream.urls).toEqual([]);
  project.state = 'waiting';
  leads = [session];
  fireEvent(window, new Event('focus'));
  await screen.findByRole('region', { name: 'Chat with demo' }, { timeout: 2500 });
  expect(screen.queryByText(/did not become available/)).toBeNull();
  expect(starts()).toHaveLength(state === 'not running' ? 1 : 0);
});
it('opens a notification session and follows replacements for its remembered project', async () => {
  window.history.replaceState(null, '', '/#/sessions/demo%3Aone'); render(<App />);
  await screen.findByRole('region', { name: 'Chat with demo' });
  await waitFor(() => expect(localStorage.getItem('niles.activeProject')).toBe('demo'));
  expect(await screen.findByLabelText('Message agent')).toBeDefined();
  const previous = Stream.latest;
  leads = [{ ...leads[0], id: 'demo:replacement' }];
  fireEvent(window, new Event('focus'));
  await waitFor(() => expect(Stream.latest.url).toBe('/api/sessions/demo%3Areplacement/events'));
  expect(previous.close).toHaveBeenCalled();
});
it('does not open a different remembered project for an expired notification', async () => {
  localStorage.setItem('niles.activeProject', 'demo');
  window.history.replaceState(null, '', '/#/sessions/expired'); render(<App />);
  await screen.findByText(/This project’s lead is not running/);
  expect(Stream.urls).toEqual([]);
});
it('closes the menu with Escape or its backdrop', async () => {
  render(<App />); await screen.findByText('Open projects on the sidebar.');
  openMenu(); fireEvent.keyDown(screen.getByRole('navigation'), { key: 'Escape' });
  expect(screen.queryByRole('navigation')).toBeNull();
  openMenu(); fireEvent.click(screen.getByRole('button', { name: 'Dismiss menu' }));
  expect(screen.queryByRole('navigation')).toBeNull();
});
it('checks project API versions before parsing and rejects malformed compatible data', async () => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true, json: async () => ({ api_version: 99, projects: 'changed' }) }));
  expect(await projects()).toEqual({ api_version: 99, projects: [] });
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true, json: async () => ({ api_version: 2, projects: [{ name: 'bad', state: 'unknown', workers: [] }] }) }));
  await expect(projects()).rejects.toThrow();
});

it('opens worker transcripts and exposes confirmed lifecycle actions with refetch', async () => {
  const fetcher = serveLocal({ projects: [{ ...registered[0], workers: registered[0].workers.filter(worker => !('error' in worker)) }], sessions: leads });
  const initial = fetcher.getMockImplementation()!;
  fetcher.mockImplementation((url, options) => options?.method
    ? Promise.resolve({ status: String(url).endsWith(review) ? 404 : 200 } as Response) : initial(url, options));
  const confirm = vi.spyOn(window, 'confirm').mockReturnValue(false);
  render(<App />); await screen.findByText('Open projects on the sidebar.'); openMenu();
  expandProject('demo');
  fireEvent.click(screen.getByRole('button', { name: 'nav', exact: true }));
  fireEvent.click(screen.getByRole('button', { name: 'Open nav chat' }));
  await screen.findByRole('region', { name: 'Chat with nav' });
  expect(Stream.urls).toContain(`/api/projects/demo/workers/nav/launches/${nav}/events`);
  openMenu(); expandProject('demo');
  fireEvent.click(screen.getByRole('button', { name: 'Stop demo' }));
  expect(fetcher.mock.calls.some(([, options]) => options?.method === 'DELETE')).toBe(false);
  confirm.mockReturnValue(true);
  for (const [label, url] of [
    ['Stop demo', '/api/projects/demo/session'],
    ['Close review', `/api/projects/demo/workers/review/launches/${review}`],
  ]) {
    expandProject('demo');
    if (label === 'Close review') fireEvent.click(screen.getByRole('button', { name: 'review', exact: true }));
    const before = fetcher.mock.calls.filter(([url]) => url === '/api/projects').length;
    fireEvent.click(screen.getByRole('button', { name: label }));
    await waitFor(() => expect(fetcher).toHaveBeenCalledWith(url, expect.objectContaining({ method: 'DELETE', cache: 'no-store' })));
    if (label === 'Stop demo') {
      const request = fetcher.mock.calls.find(([path, options]) => path === url && options?.method === 'DELETE');
      expect(JSON.parse(String(request?.[1]?.body))).toMatchObject({ nav, review });
    }
    await waitFor(() => expect(fetcher.mock.calls.filter(([url]) => url === '/api/projects').length).toBeGreaterThan(before));
  }
  confirm.mockRestore();
});
it('expands only one project, supports collapsing it, and preserves expansion on refresh', async () => {
  render(<App />); await screen.findByText('Open projects on the sidebar.'); openMenu();
  expandProject('demo');
  expect(screen.getByRole('button', { name: 'demo', expanded: true })).toBeDefined();
  expect(screen.getByRole('button', { name: 'Stop demo' })).toBeDefined();
  expect(screen.getByRole('button', { name: 'nav', exact: true })).toBeDefined();
  expandProject('offline');
  expect(screen.getByRole('button', { name: 'demo', expanded: false })).toBeDefined();
  expect(screen.queryByRole('button', { name: 'Stop demo' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'nav', exact: true })).toBeNull();
  expect(screen.getByRole('button', { name: 'Open offline lead chat' })).toBeDefined();
  fireEvent(window, new Event('focus'));
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(5));
  expect(screen.getByRole('button', { name: 'offline', expanded: true })).toBeDefined();
  fireEvent.click(screen.getByRole('button', { name: 'offline', exact: true }));
  expect(screen.queryByRole('button', { name: 'Open offline lead chat' })).toBeNull();
  expect(screen.queryByRole('region', { name: /Chat with/ })).toBeNull();
});
it.each([
  ['not running', 403, /operate.*grant/], ['not running', 404, /no longer registered/],
  ['not running', 409, /<b>No saved manifest<\/b>/], ['missing', 0, /directory.*missing/],
  ['running', 0, /lead chat.*unavailable.*unreadable/],
  ['unavailable', 0, /lead chat.*unavailable.*ownership/],
] as const)('explains a %s lead failure (%s)', async (state, status, message) => {
  const project = state === 'unavailable'
    ? { ...registered[1], state: 'not running' as const, target_unavailable: true, session_error: 'session ownership is unavailable' }
    : { ...registered[1], state };
  const fetcher = serveLocal({ projects: [project], sessions: [] });
  const load = fetcher.getMockImplementation()!;
  fetcher.mockImplementation((url, options) => options?.method === 'PUT' && status
    ? Promise.resolve(new Response('<b>No saved manifest</b>', { status })) : load(url, options));
  render(<App />); openMenu();
  await screen.findByRole('button', { name: 'offline', exact: true });
  expandProject('offline');
  fireEvent.click(screen.getByRole('button', { name: 'Open offline lead chat' }));
  expect((await screen.findByRole('alert')).textContent).toMatch(message);
  expect(fetcher.mock.calls.some(([, options]) => options?.method === 'PUT')).toBe(status !== 0);
});

it('describes live projects and offers explicit choices for conflicting targets', () => {
  const states = ['starting', 'running', 'waiting', 'not running', 'missing'] as const;
  const props = { openProject: vi.fn(), openCandidate: vi.fn(), openWorker: vi.fn(), refresh: vi.fn() };
  const { rerender } = render(<Navigation projects={[]} {...props} />);
  for (const [index, state] of states.entries()) {
    rerender(<Navigation projects={[{ name: 'sample', state, workers: [] }]} {...props} />);
    const button = screen.getByRole('button', { name: 'sample', expanded: false, description: index < 3 ? 'live' : '' });
    expect(button.querySelector('[role="img"]') !== null).toBe(index < 3);
  }
  const herdr = { id: 'herdr-live', label: 'herdr desk' };
  const project: Project = { name: 'sample', state: 'not running', workers: [],
    session_candidates: [{ id: 'tmux-live', label: 'tmux desk' }, herdr] };
  rerender(<Navigation projects={[project]} {...props} />);
  fireEvent.click(screen.getByRole('button', { name: 'sample', expanded: false }));
  expect(screen.queryByRole('button', { name: 'Open sample lead chat' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Open herdr desk' }));
  expect(props.openCandidate).toHaveBeenCalledWith(project, herdr);
  expect(props.openProject).not.toHaveBeenCalled();
});

it('nests worker actions one at a time, labels skills and loss, and resets on project changes', async () => {
  render(<App />); await screen.findByText('Open projects on the sidebar.'); openMenu(); expandProject('demo');
  const nav = screen.getByRole('button', { name: 'nav', description: 'worker working', expanded: false });
  const review = screen.getByRole('button', { name: 'review', description: 'reviewer · Lost', expanded: false });
  expect(screen.queryByRole('button', { name: /Open nav chat|Close nav|Close review/ })).toBeNull();
  fireEvent.click(nav);
  expect(screen.getByRole('button', { name: 'Open nav chat' })).toBeDefined();
  expect(screen.getByRole('button', { name: 'Close nav' })).toBeDefined();
  fireEvent.click(review);
  expect(nav.getAttribute('aria-expanded')).toBe('false');
  expect(screen.queryByRole('button', { name: 'Close nav' })).toBeNull();
  expect(screen.getByRole('button', { name: 'Close review' })).toBeDefined();
  fireEvent.click(review);
  expect(screen.queryByRole('button', { name: 'Close review' })).toBeNull();
  fireEvent.click(nav); expandProject('offline'); expandProject('demo');
  expect(screen.getByRole('button', { name: 'nav', expanded: false })).toBeDefined();
  expect(screen.queryByRole('button', { name: 'Open nav chat' })).toBeNull();
  expect(Stream.urls).toEqual([]);
});
