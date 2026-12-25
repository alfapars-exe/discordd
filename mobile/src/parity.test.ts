import { readFileSync } from 'fs';
import { join } from 'path';
import parity from '../parity.json';

test('the tests that parity.json names are there', () => {
  const missing = Object.entries(parity.items).filter(([, item]) => {
    if (!('done' in item)) return false;
    const [, file, name] = item.done.match(/^(\S+): (.+)$/)!;
    return !readFileSync(join(__dirname, file), 'utf8').includes(`('${name}'`);
  });
  expect(missing).toEqual([]);
});
