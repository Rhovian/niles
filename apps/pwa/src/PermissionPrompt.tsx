import { useState } from 'preact/hooks';
import { answerPermission, ApiError, connectionError, type Permission } from './api';

export function PermissionPrompt({ request, base, candidate, live }: { request: Permission; base: string; candidate?: string; live: boolean }) {
  const [sending, setSending] = useState(false);
  const [error, setError] = useState('');
  async function respond(option?: number) {
    if (sending || !live) return;
    setSending(true);
    setError('');
    try {
      await answerPermission(base, request, option === undefined ? 'Cancelled' : { Selected: option }, candidate);
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 409) {
        setError(cause.detail ?? 'This request is no longer pending.');
      } else {
        setError(`Answer not confirmed. ${connectionError(cause)}`);
        setSending(false);
      }
    }
  }
  return <fieldset disabled={sending || !live}>
    <legend>Permission requested</legend>
    <p>{request.title}</p>
    <div class="choices">
      {request.options.map((option, index) => <button key={index} type="button" onClick={() => void respond(index)}>
        <bdi>{option.name}</bdi>
        {option.name.toLowerCase() !== option.kind.replace('_', ' ') && <small>{option.kind.replace('_', ' ')}</small>}
      </button>)}
      <button type="button" onClick={() => void respond()}>Cancel</button>
    </div>
    {error && <p role="alert">{error}</p>}
  </fieldset>;
}
