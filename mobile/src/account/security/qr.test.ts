import { qrCode } from './qr';

const uri =
  'otpauth://totp/HiChat:01234567-89ab-cdef-0123-456789abcdef?algorithm=SHA1&digits=6&issuer=HiChat&period=30&secret=AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHH';
/** Its rows as numbers in base 36; jsQR, which is not in the project, read this very code. */
const known =
  'ce9i101of 6candqce9 93qk3yo9p 929ym8rj1 92r89xkkd 6cgbfql35 cenaj8hhb 1ow9sdfk boknzg9tw 9z4oa16av 1qzreputb 5x29hjau2 24k0qnu49 5h0bxux6x 9a8k34se5 5h1oroua9 42qno5hvd 5jg3xxzpt 5zw4p9eoz 8sa1bxlru 9co9izgtv 17jq8fzf5 1aqajhs2n c4j7ls0lu 9chyknraz 4ydgp394x 6kij1569f 2r39nlhd 13x8z0xqa bw6bi0jvl 4t5x2ax2f 9mk7p19w0 ammst5a8w 71hkowb67 ketzszjj 5who49iw3 7kirakcft 1kubiv4v cevm74i1j 6d58rb509 93y5qvhff 92sk0ff7c 93iyz4tw8 6dgurulrm ceemafrpn';

test('draws the very code that another reader read back', () => {
  const rows = qrCode(uri)!;
  const drawn = rows.map((row) => row.map(Number).join(''));
  const wanted = known.split(' ').map((row) => parseInt(row, 36).toString(2).padStart(45, '0'));
  expect(drawn).toEqual(wanted);
});

test('grows with the text and gives up on one that is too long', () => {
  expect(qrCode('a')).toHaveLength(21);
  expect(qrCode('ğ'.repeat(115))).toHaveLength(53);
  expect(qrCode('a'.repeat(231))).toBeUndefined();
});
