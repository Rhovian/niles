import { z } from 'zod';
import { oauthSettings } from './auth';
import { useCallback, useEffect, useRef, useState } from 'preact/hooks';
import { API_VERSION, ApiError, connectionError, gatewayUnavailable, projects, sessions, type Project, type Session, type Incompatible } from './api';

// Zod owns JSON validation; the refinement enforces our manifest's unique routing IDs.
// https://github.com/colinhacks/zod/tree/v4.6.7/packages/zod/src/v4
export const hostsSchema = oauthSettings.omit({ client_id: true }).partial({ issuer: true }).extend({
  hosts: z.array(oauthSettings.omit({ host_token_exchange: true }).partial({ issuer: true }).extend({
    id: z.string().regex(/^(?:[A-Za-z0-9][A-Za-z0-9_-]*)?$/), name: z.string().trim().min(1),
  })).min(1).refine(hosts => new Set(hosts.map(host => host.id)).size === hosts.length, 'Duplicate host ID'),
}).refine(({ hosts }) => hosts.length === 1 || hosts.every(host => host.id),
  'An empty host ID requires one host')
  .refine(({ hosts, issuer, host_token_exchange }) => !host_token_exchange ||
    new Set(hosts.map(host => JSON.stringify([host.issuer ?? issuer, host.client_id]))).size === hosts.length,
    'Configure a distinct client ID per confidential host within an issuer')
  .transform(({ hosts, issuer, host_token_exchange }, ctx) => ({ hosts: hosts.map(host => {
    const selected = host.issuer ?? issuer;
    if (!selected) {
      ctx.addIssue({ code: 'custom', message: `Missing issuer for ${host.name}` });
      return z.NEVER;
    }
    return { ...host, issuer: selected, host_token_exchange };
  }) }));
type Manifest = z.infer<typeof hostsSchema>;
type ConfiguredHost = Manifest['hosts'][number];
export type Host = Pick<ConfiguredHost, 'id' | 'name'>;
export const HOST_TIMEOUT_MS = 8_000;
const HOST_REFRESH_MS = 15_000;
export const hostPrefix = (host: Host) => host.id ? `/h/${host.id}` : '';
export { qualified } from './notification';
type Availability = { state: 'loading' | 'asleep' | 'unreachable' | 'sign-in' } | { state: 'error'; error: string } |
  Incompatible | { state: 'ready'; projects: Project[]; sessions: Session[] };
export type HostState = ConfiguredHost & Availability;

export function hostFailure(cause: unknown): { state: 'asleep' | 'unreachable' } | { state: 'error'; error: string } {
  if (cause instanceof TypeError) return { state: 'unreachable' };
  return cause instanceof DOMException && cause.name === 'TimeoutError'
    || cause instanceof ApiError && gatewayUnavailable(cause.status)
    ? { state: 'asleep' } : { state: 'error', error: connectionError(cause) };
}

export async function configuredHosts(signal: AbortSignal): Promise<Manifest> {
  const response = await fetch('/hosts.json', { cache: 'no-store', signal });
  if (!response.ok) throw new ApiError(response.status, `Cannot load hosts.json (HTTP ${response.status}).`);
  return hostsSchema.parse(await response.json());
}
export function useHosts() {
  const [hosts, setHosts] = useState<HostState[]>([]);
  const [error, setError] = useState('');
  const refreshHosts = useRef<(hostId?: string) => void>(() => {});
  const refresh = useCallback((hostId?: string) => refreshHosts.current(hostId), []);
  const revisions = useRef(new Map<string, number>());
  const onStatus = useCallback((hostId: string, status: Session) => {
    revisions.current.set(hostId, (revisions.current.get(hostId) ?? 0) + 1);
    setHosts(old => old.map(item => item.id === hostId && item.state === 'ready'
      ? { ...item, sessions: item.sessions.map(session => session.id === status.id ? status : session) } : item));
  }, []);
  useEffect(() => {
    const controller = new AbortController();
    const inFlight = new Set<string>();
    const update = (host: ConfiguredHost, availability: Availability) => {
      if (!controller.signal.aborted) setHosts(old => old.map(item => item.id === host.id ? { ...host, ...availability } : item));
    };
    const load = async (host: ConfiguredHost) => {
      if (inFlight.has(host.id)) return;
      inFlight.add(host.id);
      const revision = revisions.current.get(host.id);
      const request = new AbortController();
      const cancel = () => request.abort();
      controller.signal.addEventListener('abort', cancel, { once: true });
      const timeout = setTimeout(() => request.abort(new DOMException('Host request timed out', 'TimeoutError')), HOST_TIMEOUT_MS);
      try {
        const [response, navigation] = await Promise.all([
          sessions(request.signal, hostPrefix(host)), projects(request.signal, hostPrefix(host)),
        ]);
        const version = response.api_version === API_VERSION ? navigation.api_version : response.api_version;
        if (version !== API_VERSION) update(host, { state: 'incompatible', version });
        else if (!controller.signal.aborted) setHosts(old => old.map(item => item.id === host.id ? {
          ...host, state: 'ready', projects: navigation.projects,
          // An SSE status received after this request started is newer than its snapshot.
          sessions: revision !== revisions.current.get(host.id) && item.state === 'ready' ? item.sessions : response.sessions,
        } : item));
      } catch (cause) {
        update(host, cause instanceof ApiError && cause.status === 401 ? { state: 'sign-in' } : hostFailure(cause));
      } finally {
        clearTimeout(timeout); controller.signal.removeEventListener('abort', cancel);
        request.abort(); inFlight.delete(host.id);
      }
    };
    void configuredHosts(controller.signal).then(({ hosts: configured }) => {
      if (controller.signal.aborted) return;
      setHosts(configured.map(host => ({ ...host, state: 'loading' })));
      refreshHosts.current = hostId => {
        for (const host of configured) if (hostId === undefined || host.id === hostId) void load(host);
      };
      refresh();
    }).catch(cause => { if (!controller.signal.aborted) setError(connectionError(cause)); });
    const focus = () => refresh();
    const timer = setInterval(focus, HOST_REFRESH_MS);
    window.addEventListener('focus', focus);
    return () => { controller.abort(); clearInterval(timer); window.removeEventListener('focus', focus); };
  }, [refresh]);
  return { hosts, error, refresh, onStatus };
}
