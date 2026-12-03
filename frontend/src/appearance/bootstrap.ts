import '../themes/index.css';
import { initializeAppearance } from './store';
import { connectNativeAppearance } from './native';

initializeAppearance();
connectNativeAppearance();
