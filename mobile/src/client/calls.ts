/** Gives livekit-client the WebRTC of the phone. Imported right after globals. */
import { registerGlobals } from '@livekit/react-native';

// It brings its own URL; what files.ts did to ours has to stay.
const { createObjectURL, revokeObjectURL } = URL;
registerGlobals();
Object.assign(URL, { createObjectURL, revokeObjectURL });
