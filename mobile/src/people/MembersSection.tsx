import { useState } from 'react';
import { View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { Field } from '../ui/controls';
import { space } from '../ui/theme';
import { useLoadedMembers } from './access';
import { Some } from './FriendsScreen';
import { matches, memberName } from './names';
import { Note, PersonRow } from './Person';

/** Everyone in the server; what may be done about someone is on their profile. */
export function MembersSection({ serverId }: { serverId: string }) {
  const { t } = useTranslation('settings');
  const navigation = useNavigation();
  const { members, status, retry } = useLoadedMembers(serverId);
  const [query, setQuery] = useState('');
  const found = members.filter((member) => matches(member, query));
  return (
    <>
      <View style={{ padding: space[4] }}>
        <Field
          label={t('phone:people.searchMembers')}
          value={query}
          onChangeText={setQuery}
          autoCapitalize="none"
          autoCorrect={false}
          testID="member-search"
        />
      </View>
      {members.length === 0 &&
        (status === 'error' ? (
          <Note text={t('phone:people.membersError')} onRetry={retry} />
        ) : (
          <Note text={t('common:loading')} />
        ))}
      {members.length > 0 && found.length === 0 && <Note text={t('common:noResults')} />}
      <Some
        key={query}
        people={found}
        render={(member) => (
          <PersonRow
            key={member.id}
            id={member.id}
            name={memberName(member)}
            avatarUrl={member.avatar_url}
            animatedUrl={member.avatar_animated_url}
            detail={member.roles.map(({ name }) => name).join(', ') || t('memberNoRoles')}
            onPress={() => navigation.navigate('Profile', { userId: member.id, serverId })}
            testID={`member-${member.id}`}
          />
        )}
      />
    </>
  );
}
