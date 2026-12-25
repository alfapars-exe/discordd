import { fireEvent, screen, waitFor } from '@testing-library/react-native';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { sent, server, signIn, user } from '../../test/app';
import { changes, choose, open, press, storePreferences, toggle } from './testing';

const on = (id: string) => screen.getByTestId(id).props.value;

beforeEach(() => storePreferences());

test('notifications: only what was changed is sent, and muting everything locks the sounds', async () => {
  await signIn();
  await open('notifications');
  expect(on('notify-streamNotifications')).toBe(true);
  expect(on('notify-onlineFriendNotifications')).toBe(false);
  await toggle('notify-onlineFriendNotifications', true);
  await choose('notify-reactionMode', 'all');
  await choose('notify-soundPack', 'soft');
  await toggle('notify-voiceJoinSound', false);
  await toggle('notify-muteAllSounds', true);
  expect(screen.getByTestId('notify-messageSound')).toBeDisabled();
  expect(on('notify-messageSound')).toBe(true);
  expect(await changes()).toEqual([
    {
      notifications: {
        onlineFriendNotifications: true,
        reactionMode: 'all',
        soundPack: 'soft',
        voiceJoinSound: false,
        muteAllSounds: true,
      },
    },
  ]);
});

test('email: single categories, and leaving all of them at once', async () => {
  storePreferences({ email_preferences: { tips: false } });
  await signIn();
  await open('notifications');
  await waitFor(() => expect(on('email-tips')).toBe(false));
  for (const name of ['communication', 'social', 'announcements', 'recommendations']) {
    expect(on(`email-${name}`)).toBe(true);
    await toggle(`email-${name}`, false);
  }
  await toggle('email-tips', true);
  await toggle('email-unsubscribe', true);
  expect(screen.getByTestId('email-tips')).toBeDisabled();
  expect(on('email-tips')).toBe(false);
  expect(await changes()).toEqual([
    {
      email_preferences: {
        communication: false,
        social: false,
        announcements: false,
        recommendations: false,
        tips: true,
        marketingUnsubscribed: true,
      },
    },
  ]);
});

test('privacy: filters, friend requests and consents', async () => {
  await signIn();
  await open('privacy');
  await choose('privacy-sensitiveMedia-channels', 'block');
  await choose('privacy-disturbingMedia-friendDMs', 'blur');
  await choose('privacy-spamFilter', 'all');
  // The first change must not turn the other two off.
  await toggle('privacy-friend-everyone', false);
  expect(on('privacy-friend-mutual')).toBe(true);
  await toggle('privacy-personalizedFriendMessages', false);
  await choose('privacy-profileAudience', 'friends_only');
  expect(on('privacy-improvementTelemetry')).toBe(false);
  await toggle('privacy-improvementTelemetry', true);
  await toggle('privacy-experiencePersonalization', true);
  await toggle('privacy-shareProfileUpdates', false);
  await toggle('privacy-shareOnlineUpdates', false);
  await toggle('privacy-shareStreamUpdates', true);
  await toggle('privacy-clipVoiceConsent', true);
  expect(await changes()).toEqual([
    {
      privacy: {
        sensitiveMedia: { channels: 'block' },
        disturbingMedia: { friendDMs: 'blur' },
        spamFilter: 'all',
        friendRequests: { everyone: false, mutual: true, server: true },
        personalizedFriendMessages: false,
        profileAudience: 'friends_only',
        improvementTelemetry: true,
        experiencePersonalization: true,
        shareProfileUpdates: false,
        shareOnlineUpdates: false,
        shareStreamUpdates: true,
        clipVoiceConsent: true,
      },
    },
  ]);
});

test('privacy: direct messages of members, in general and for one server', async () => {
  await signIn();
  await open('privacy');
  await toggle('privacy-serverDMDefault', false);
  await fireEvent.changeText(screen.getByTestId('privacy-server-search'), 'yok');
  expect(screen.queryByTestId('privacy-server-s1')).toBeNull();
  await fireEvent.changeText(screen.getByTestId('privacy-server-search'), 'EV');
  await choose('privacy-server-s1', 'true');
  expect(await changes()).toEqual([
    { privacy: { serverDMDefault: false, serverDMOverrides: { s1: true } } },
  ]);
  // The server cannot forget the choice, so the page does not offer that.
  await press('privacy-server-s1');
  expect(await screen.findByTestId('privacy-server-s1-false')).toBeTruthy();
  expect(screen.queryByTestId('privacy-server-s1-default')).toBeNull();
});

test('privacy: someone ignored is shown by name and can be heard again', async () => {
  storePreferences({ privacy: { ignoredUsers: { u2: true, u3: true, u4: false } } });
  server.answers['GET /friends'] = [
    { id: 'f1', status: 'accepted', user_id: 'u2', username: 'can', display_name: 'Can' },
  ];
  await signIn();
  await open('privacy');
  expect(await screen.findByTestId('unignore-u3')).toBeTruthy();
  expect(screen.queryByTestId('unignore-u4')).toBeNull();
  await fireEvent.changeText(screen.getByTestId('privacy-ignored-search'), 'can');
  expect(await screen.findByText('Can')).toBeTruthy();
  expect(screen.queryByTestId('unignore-u3')).toBeNull();
  await press('unignore-u2');
  expect(screen.queryByTestId('unignore-u2')).toBeNull();
  expect(await changes()).toEqual([{ privacy: { ignoredUsers: { u2: false } } }]);
});

test('privacy: who may write is kept as it was when the server refuses', async () => {
  server.answers['PATCH /users/me/profile'] = () => [500, 'down'];
  await signIn();
  await open('privacy');
  await choose('privacy-dm', 'friends_only');
  await waitFor(() => expect(sent('PATCH', '/users/me/profile')).toHaveLength(1));
  await waitFor(() => expect(screen.getByTestId('privacy-dm')).toBeEnabled());
  expect(useAuthStore.getState().user?.dm_privacy).not.toBe('friends_only');
  server.answers['PATCH /users/me/profile'] = { ...user, dm_privacy: 'friends_only' };
  await choose('privacy-dm', 'friends_only');
  await waitFor(() => expect(useAuthStore.getState().user?.dm_privacy).toBe('friends_only'));
  expect(JSON.parse(sent('PATCH', '/users/me/profile').at(-1)!.body)).toEqual({
    dm_privacy: 'friends_only',
  });
});
