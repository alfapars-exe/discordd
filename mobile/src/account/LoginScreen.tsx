import { useCallback, useEffect, useState } from 'react';
import { BackHandler } from 'react-native';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { Login } from './signedOut/Login';
import { Register } from './signedOut/Register';
import { ForgotPassword, ResetPassword } from './signedOut/Recovery';
import { VerifyEmail } from './signedOut/VerifyEmail';

const pages = {
  login: Login,
  register: Register,
  forgot: ForgotPassword,
  reset: ResetPassword,
  verify: VerifyEmail,
};
export type SignedOutPage = { open: (page: keyof typeof pages) => void };

/** Everything before an account is open; the app's navigator does not exist yet. */
export function LoginScreen() {
  const [name, setName] = useState<keyof typeof pages>('login');
  const clearError = useAuthStore((s) => s.clearError);
  const open = useCallback(
    (page: keyof typeof pages) => {
      clearError();
      setName(page);
    },
    [clearError],
  );
  useEffect(() => {
    if (name === 'login') return;
    const back = BackHandler.addEventListener('hardwareBackPress', () => {
      open(name === 'reset' ? 'forgot' : 'login');
      return true;
    });
    return () => back.remove();
  }, [name, open]);
  const Body = pages[name];
  return <Body open={open} />;
}
