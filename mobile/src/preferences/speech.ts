/** The part of the browser's speech synthesis that client/src/utils/textToSpeech.ts uses. */
import NativeSpeech from './NativeSpeech';

class Utterance {
  lang = '';
  rate = 1;
  constructor(readonly text: string) {}
}

export const stopSpeaking = () => NativeSpeech?.stop();

if (NativeSpeech) {
  Object.assign(globalThis, {
    SpeechSynthesisUtterance: Utterance,
    speechSynthesis: {
      speak: ({ text, lang, rate }: Utterance) => NativeSpeech?.speak(text, lang, rate),
      cancel: stopSpeaking,
    },
  });
}
