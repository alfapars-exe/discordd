import { contains } from './contains';

test('finds Turkish text on a phone of any language', () => {
  expect(contains('İki aşamalı doğrulama', ' iki AŞAMALI ')).toBe(true);
  expect(contains('IŞIK', 'ışık')).toBe(true);
  expect(contains('Ada', 'b')).toBe(false);
  expect(contains(null, 'a')).toBe(false);
  expect(contains(null, '')).toBe(true);
});
