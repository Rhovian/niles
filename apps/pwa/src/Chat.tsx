import { EventSource } from 'eventsource';
import { apiFetch } from './auth';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { ApiError, type Permission, permissionsSchema, type Connection, type Session, type Turn, RECENT_TURN_LIMIT, TAILNET_UNREACHABLE, connectionError, gatewayUnavailable, scoped, sendMessage, sessionSchema, snapshotSchema, turnSchema } from './api';
import { createPortal } from 'preact/compat';
import { Markdown } from './Markdown';
import { PermissionPrompt } from './PermissionPrompt';

const BOTTOM_TOLERANCE_PX = 2;
const HISTORY_NOTICE_MS = 5_000;

type ChatTurn = Turn & { local?: { id: string; sent: boolean } };

// Preact reconciles keyed children; transcript echoes must retain the local key and position.
// https://github.com/preactjs/preact/blob/11.0.1/src/diff/children.js
function mergeTurns(current: ChatTurn[], incoming: Turn[]): ChatTurn[] {
  return incoming.reduce((turns, turn) => {
    const existing = turns.findIndex(item => item.id === turn.id);
    const index = existing >= 0 ? existing : turn.role === 'user'
      ? turns.findIndex(item => item.local?.id === item.id && item.text === turn.text) : -1;
    const local = turns[index]?.local;
    const received = local ? { ...turn, local: { ...local, sent: true } } : turn;
    return index < 0 ? [...turns, received] : turns.map((item, i) => i === index ? received : item);
  }, current);
}
export function Chat({ base, candidate, id, title, subtitle, pane, headerTarget, working, onStatus }: { base: string; candidate?: string; id: string; title: string; subtitle: string; pane?: string; headerTarget?: HTMLElement | null; working?: boolean; onStatus?: (session: Session) => void }) {
  const [history, setHistory] = useState<{ turns: ChatTurn[]; truncated: boolean }>({ turns: [], truncated: false });
  const [permissions, setPermissions] = useState<Permission[]>([]);
  const [historyNoticeDismissed, setHistoryNoticeDismissed] = useState(false);
  const [connection, setConnection] = useState<Connection>('catching up');
  const [readOnly, setReadOnly] = useState(false);
  const [streamError, setStreamError] = useState('');
  const [sendError, setSendError] = useState('');
  const [waitingForReply, setWaitingForReply] = useState(false);
  const [draft, setDraft] = useState('');
  const [attempt, setAttempt] = useState(0);
  const transcript = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  const previousTop = useRef(0);
  const followLatest = useCallback(() => {
    const element = transcript.current;
    if (following.current && element) {
      element.scrollTop = element.scrollHeight;
      previousTop.current = element.scrollTop;
    }
  }, []);
  useEffect(() => {
    setConnection('catching up'); setStreamError('');
    const stream = new EventSource(new URL(scoped(`${base}/events`, candidate), location.origin), { fetch: async (url, options) => {
      const response = await apiFetch(url, options);
      // EventSource retries rejected fetches but permanently closes on a non-200 response.
      // https://github.com/EventSource/eventsource/blob/v4.1.0/src/EventSource.ts
      if (gatewayUnavailable(response.status)) throw new ApiError(response.status);
      return response;
    } });
    const receive = (name: string, accept: (data: unknown) => void) => {
      stream.addEventListener(name, event => {
        try { accept(JSON.parse((event as MessageEvent<string>).data)); }
        catch (cause) {
          stream.close(); setConnection('disconnected');
          setStreamError(`Invalid event from API: ${String(cause)}`);
        }
      });
    };
    // A snapshot, rather than open, proves catch-up completed.
    stream.onerror = () => {
      if (stream.readyState === EventSource.CLOSED) {
        setConnection('disconnected');
        setStreamError('Session stream closed. Check access permissions, session availability, and API compatibility, then reconnect.');
      } else setConnection('reconnecting');
    };
    receive('snapshot', data => {
      const { permissions, read_only, ...snapshot } = snapshotSchema.parse(data);
      setReadOnly(read_only);
      setPermissions(permissions);
      const ids = new Set(snapshot.turns.map(turn => turn.id));
      setHistory(old => ({ ...snapshot, turns: mergeTurns(old.turns.filter(turn => turn.local?.id === turn.id || ids.has(turn.id)), snapshot.turns) }));
      setWaitingForReply(snapshot.turns.at(-1)?.role === 'user');
      setConnection('live'); setSendError('');
    });
    receive('permissions', data => setPermissions(permissionsSchema.parse(data)));
    receive('turn', data => {
      const turn = turnSchema.parse(data);
      setWaitingForReply(turn.role === 'user');
      setHistory(old => {
        const turns = mergeTurns(old.turns, [turn]);
        return { turns: turns.filter((item, index) => index >= turns.length - RECENT_TURN_LIMIT || item.local?.id === item.id), truncated: old.truncated || turns.length > RECENT_TURN_LIMIT };
      });
    });
    receive('status', data => {
      const status = sessionSchema.parse(data);
      if (status.id !== id) throw new Error('Status session does not match stream');
      onStatus?.(status);
    });
    return () => stream.close();
  }, [base, candidate, id, onStatus, attempt]);
  useEffect(() => {
    if (!history.truncated) return;
    const timer = setTimeout(() => setHistoryNoticeDismissed(true), HISTORY_NOTICE_MS);
    return () => clearTimeout(timer);
  }, [history.truncated]);
  const latest = history.turns.at(-1);
  useLayoutEffect(followLatest, [followLatest, history.turns.length, latest?.local?.id ?? latest?.id, latest?.text]);
  useLayoutEffect(() => {
    // ResizeObserver covers viewport reflow and Markdown height changes, unlike transcript events.
    // https://developer.mozilla.org/en-US/docs/Web/API/ResizeObserver
    const observer = new ResizeObserver(followLatest);
    if (transcript.current) observer.observe(transcript.current);
    if (content.current) observer.observe(content.current);
    window.visualViewport?.addEventListener('resize', followLatest);
    return () => { observer.disconnect(); window.visualViewport?.removeEventListener('resize', followLatest); };
  }, [followLatest]);
  const canSend = connection === 'live' && !readOnly && draft.trim().length > 0;
  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!canSend) return;
    const localId = crypto.randomUUID();
    const message: ChatTurn = { id: localId, role: 'user', text: draft, local: { id: localId, sent: false } };
    setDraft(''); setSendError(''); setWaitingForReply(true);
    setHistory(old => ({ ...old, turns: [...old.turns, message] }));
    try {
      await sendMessage(base, { text: message.text }, candidate);
      setHistory(old => ({ ...old, turns: old.turns.map(turn => turn.local?.id === localId ? { ...turn, local: { id: localId, sent: true } } : turn) }));
      setSendError('');
    } catch (cause) {
      setHistory(old => ({ ...old, turns: old.turns.filter(turn => turn.id !== localId) }));
      setWaitingForReply(false);
      // Preserve anything typed while this request was in flight.
      setDraft(current => current ? `${current}\n${message.text}` : message.text);
      setSendError(`Send was not confirmed. Draft restored; check the transcript before sending again. ${connectionError(cause)}`);
    }
  }
  const replying = !permissions.length && (working ?? waitingForReply) && connection === 'live';
  const heading = <><h2 title={pane ?? title}>{pane ?? title}</h2><small title={subtitle}>{subtitle}</small></>;
  return <section class="chat" aria-label={`Chat with ${title}`}>
    {headerTarget ? createPortal(heading, headerTarget) : <header>{heading}</header>}
    {connection === 'catching up' && <p class="banner" role="status">Catching up…</p>}
    {connection === 'reconnecting' && <p class="banner" role="alert">{TAILNET_UNREACHABLE}</p>}
    {streamError && <p class="banner" role="alert">{streamError} <button onClick={() => setAttempt(old => old + 1)}>Reconnect</button></p>}
    {sendError && <p class="banner" role="alert">{sendError}</p>}
    {history.truncated && !historyNoticeDismissed && <p class="banner">Showing the most recent {RECENT_TURN_LIMIT} turns. Earlier history is available at the desk.</p>}
    <div class="transcript" ref={transcript} aria-label="Transcript" aria-live="polite" onScroll={event => {
      const element = event.currentTarget;
      if (element.scrollHeight - element.clientHeight - element.scrollTop <= BOTTOM_TOLERANCE_PX) following.current = true;
      else if (element.scrollTop < previousTop.current) following.current = false;
      previousTop.current = element.scrollTop;
    }}><div class="messages" ref={content}>
      {history.turns.map(turn => <article class={`bubble ${turn.role}`} key={turn.local?.id ?? turn.id}>
        <small>{turn.role === 'agent' ? 'Agent' : turn.local ? turn.local.sent ? 'You · Sent' : 'You · Sending…' : 'You'}</small><Markdown text={turn.text} />
      </article>)}
      {(waitingForReply || working) && <div class="bubble reply-wait" role="status" aria-label="Waiting for reply"
        aria-hidden={!replying} style={{ visibility: replying ? 'visible' : 'hidden' }}>
        <span aria-hidden="true" /><span aria-hidden="true" /><span aria-hidden="true" />
      </div>}
    </div></div>
    {permissions.length > 0 && <div class="permissions" aria-live="polite">
      {permissions.map(request => <PermissionPrompt key={request.instance} request={request} base={base} candidate={candidate} live={connection === 'live'} />)}
    </div>}
    <form onSubmit={submit}>
      <label for="message">{readOnly ? 'Read-only chat. You need an “operate” grant to send messages.' : 'Message agent'}</label>
      <div class="composer"><textarea id="message" rows={2} readOnly={readOnly} value={draft} onInput={event => setDraft(event.currentTarget.value)} />
        <button disabled={!canSend} type="submit">Send</button></div>
    </form>
  </section>;
}
