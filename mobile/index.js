import './src/client/globals';
import './src/client/audio';
import './src/client/network';
import './src/client/calls';
import './src/client/errors';
import './src/preferences/speech';
import { AppRegistry } from 'react-native';
import App from './src/App';
import { name as appName } from './app.json';

AppRegistry.registerComponent(appName, () => App);
