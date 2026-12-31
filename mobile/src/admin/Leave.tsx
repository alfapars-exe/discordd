import { useEffect } from 'react';
import { useNavigation } from '@react-navigation/native';

/** Shown in place of a page that is done: goes back to the one before. */
export function Leave() {
  const navigation = useNavigation();
  useEffect(() => navigation.goBack(), [navigation]);
  return null;
}
