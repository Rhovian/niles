import { z } from 'zod';
import { apiFetch } from './auth';

export const API_VERSION = 2;
export const sessionSchema = z.object({
  id: z.string().min(1), project: z.string(),
  agent: z.object({ family: z.string(), model: z.string().optional(), entry_skill: z.string() }),
  waiting: z.boolean(), worker_count: z.number().int().nonnegative(),
});
export type Session = z.infer<typeof sessionSchema>;
export const sessionsSchema = z.object({ api_version: z.number().int(), sessions: z.array(sessionSchema) });
export const projectSchema = z.object({
  session_error: z.string().optional(),
  target_unavailable: z.boolean().optional(),
  session_target: z.string().optional(),
  session_candidates: z.array(z.object({ id: z.string(), label: z.string() })).optional(),
  name: z.string().min(1), lead_state: z.enum(['working', 'starting', 'waiting']).optional(), state: z.enum(['missing', 'not running', 'running', 'starting', 'waiting']),
  workers: z.array(z.union([z.object({ id: z.string().min(1), error: z.string() }), z.object({ generation: z.uuid(), model: z.string().optional(), id: z.string().min(1), skill: z.string().regex(/^[A-Za-z0-9_-]+$/), lost: z.boolean(), state: z.enum(['idle', 'working', 'starting']).optional() })])),
});
export const isReadableWorker = (worker: Project['workers'][number]) => 'skill' in worker;
export type Project = z.infer<typeof projectSchema>;
export type Worker = Extract<Project['workers'][number], { generation: string }>;
const projectsSchema = z.object({ api_version: z.number().int(), projects: z.array(projectSchema) });
export async function projects(signal?: AbortSignal, prefix = '') {
  const result = await getJson(`${prefix}/api/projects`, projectsSchema, signal);
  return result.state === 'ready' ? result.data : { api_version: result.version, projects: [] };
}
export const turnSchema = z.object({
  id: z.string().min(1), role: z.enum(['agent', 'user']), text: z.string(),
});
export type Turn = z.infer<typeof turnSchema>;
export const RECENT_TURN_LIMIT = 200;
export const permissionsSchema = z.array(z.object({
  instance: z.string().min(1), title: z.string(),
  options: z.array(z.object({ name: z.string(), kind: z.enum(['allow_once', 'allow_always', 'reject_once', 'reject_always']) })),
}));
export type Permission = z.infer<typeof permissionsSchema>[number];
export const snapshotSchema = z.object({
  read_only: z.boolean().default(false),
  turns: z.array(turnSchema).max(RECENT_TURN_LIMIT), truncated: z.boolean(), permissions: permissionsSchema.default([]),
});
export type Message = { text: string };
export type Connection = 'live' | 'reconnecting' | 'catching up' | 'disconnected';

export const gatewayUnavailable = (status: number) => [502, 503, 504].includes(status);

export class ApiError extends Error {
  constructor(readonly status: number, readonly detail?: string) { super(detail ?? `API request failed (${status})`); }
}
export type Incompatible = { state: 'incompatible'; version: number };
const apiVersionSchema = z.object({ api_version: z.number().int() });
export function incompatibleMessage(version: number) {
  return `Update the web app. API version ${version} requires a matching release (this app supports ${API_VERSION}).`;
}
export async function getJson<T>(path: string, schema: z.ZodType<T>, signal?: AbortSignal): Promise<{ state: 'ready'; data: T } | Incompatible> {
  const response = await apiFetch(path, { signal });
  if (!response.ok) throw new ApiError(response.status);
  const data: unknown = await response.json();
  const { api_version } = apiVersionSchema.parse(data);
  return api_version === API_VERSION ? { state: 'ready', data: schema.parse(data) }
    : { state: 'incompatible', version: api_version };
}
export async function sessions(signal?: AbortSignal, prefix = '') {
  const result = await getJson(`${prefix}/api/sessions`, sessionsSchema, signal);
  return result.state === 'ready' ? result.data : { api_version: result.version, sessions: [] };
}
export async function sendMessage(base: string, message: Message, candidate?: string) {
  const registration = base.includes('/api/sessions/') && 'serviceWorker' in navigator ? await navigator.serviceWorker.getRegistration() : undefined;
  const subscription = await registration?.pushManager.getSubscription();
  const fingerprint = subscription ? new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(subscription.endpoint))) : undefined;
  const sender_device = fingerprint ? btoa(String.fromCharCode(...fingerprint)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '') : undefined;
  await post(scoped(`${base}/message`, candidate), { ...message, sender_device });
}
export function answerPermission(base: string, { instance }: Permission, answer: 'Cancelled' | { Selected: number }, candidate?: string) {
  return post(scoped(`${base}/permission`, candidate), { instance, answer });
}
async function post(path: string, body: unknown) {
  const response = await apiFetch(path, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
  });
  if (response.status !== 200) throw new ApiError(response.status, response.status === 409 ? await response.text() || undefined : undefined);
}
export function upsertTurn(turns: Turn[], incoming: Turn): Turn[] {
  const index = turns.findIndex(turn => turn.id === incoming.id);
  return index < 0 ? [...turns, incoming] : turns.map((turn, i) => i === index ? incoming : turn);
}
export const TAILNET_UNREACHABLE = 'Cannot reach Niles; your tailnet may be disconnected. Reconnect Tailscale and try again.';
export function connectionError(cause: unknown): string {
  if (cause instanceof ApiError) return cause.message;
  return cause instanceof TypeError ? TAILNET_UNREACHABLE : `Invalid API response: ${String(cause)}`;
}

export const scoped = (url: string, candidate?: string) => candidate ? `${url}?candidate=${encodeURIComponent(candidate)}` : url;
export const leadBase = (id: string, prefix = '') => `${prefix}/api/sessions/${encodeURIComponent(id)}`;
export const workerBase = (project: string, worker: Worker, prefix = '') => `${prefix}/api/projects/${encodeURIComponent(project)}/workers/${encodeURIComponent(worker.id)}/launches/${worker.generation}`;

async function request(method: 'PUT' | 'DELETE', url: string, options: RequestInit = {}) {
  const response = await apiFetch(url, { ...options, method });
  if (response.status === 200 || (method === 'DELETE' && response.status === 404)) return;
  if (method === 'PUT') {
    if (response.status === 401) throw new ApiError(401, 'Sign in to this host and try again.');
    if (response.status === 403) throw new ApiError(403, 'You need an “operate” grant to start this project.');
    if (response.status === 404) throw new ApiError(404, 'This project is no longer registered on this host.');
  }
  throw new ApiError(response.status, response.status === 409 ? await response.text() : undefined);
}
export const startProject = (name: string, prefix = '', signal?: AbortSignal) => request('PUT', `${prefix}/api/projects/${encodeURIComponent(name)}/session`, { signal });
export const stopProject = (project: Project, prefix = '', candidate?: string) => request('DELETE', scoped(`${prefix}/api/projects/${encodeURIComponent(project.name)}/session`, candidate), {
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(Object.fromEntries(project.workers.filter(isReadableWorker).map(worker => [worker.id, worker.generation]))),
});
export const closeWorker = (project: string, worker: Worker, prefix = '', candidate?: string) => request('DELETE', scoped(workerBase(project, worker, prefix), candidate));
