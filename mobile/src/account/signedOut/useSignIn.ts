import { useRef } from 'react';
import { useTranslation } from 'react-i18next';
import { useServerWakeUp } from '../../../../client/src/hooks/useServerWakeUp';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { localizeAuthError } from '../../../../client/src/utils/authErrors';

/** Sends the form; where the server is asleep, waits for it and sends it once more. */
export function useSignIn(send: () => Promise<boolean>) {
  const { t } = useTranslation('auth');
  const error = useAuthStore((s) => s.error);
  const clearError = useAuthStore((s) => s.clearError);
  const last = useRef(send);

  const { state, reset } = useServerWakeUp({
    error,
    onReady: () => {
      clearError();
      void last.current();
    },
  });

  return {
    submit() {
      if (state.phase !== 'idle') reset();
      last.current = send;
      void last.current();
    },
    /** To be called when the person changes the form. */
    edited() {
      clearError();
      if (state.phase !== 'idle') reset();
    },
    waiting: state.phase === 'waking' ? t('serverWakingUpAttempt', state) : null,
    error:
      state.phase === 'waking'
        ? null
        : state.phase === 'failed'
        ? t('phone:account.serverSilent')
        : localizeAuthError(error, t),
  };
}
