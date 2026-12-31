import { CommonActions } from '@react-navigation/native';
import { followPages, navigation } from '../../navigation';
import type { VoiceRoutes } from '../routes';

/** Closes the page of a call that is over, wherever it is, and nothing else. */
export function closePages(page: keyof VoiceRoutes) {
  if (!navigation.getRootState()?.routes.some(({ name }) => name === page)) return;
  navigation.dispatch((state) => {
    const routes = state.routes.filter(({ name }) => name !== page);
    return CommonActions.reset({ ...state, routes, index: routes.length - 1 });
  });
  // Told at once, or the shared code would leave the page below as well.
  followPages();
}
