import type { CapacitorConfig } from '@capacitor/cli';

const config: CapacitorConfig = {
  appId: 'com.quantobservatory.app',
  appName: 'Quant Observatory',
  webDir: 'dist',
  server: {
    // Use `http` origin so direct Tailscale HTTP (`http://100.x.y.z:8080`)
    // is NEVER blocked by Android WebView Mixed Content protection!
    // HTTPS (`https://*.ts.net`) also works seamlessly from `http://localhost`.
    androidScheme: 'http',
    cleartext: true,
  },
  plugins: {
    SplashScreen: {
      launchAutoHide: true,
      launchShowDuration: 0,
      backgroundColor: '#0A0912',
      showSpinner: false,
    },
    StatusBar: {
      style: 'DARK',
      backgroundColor: '#1E1148',
      overlaysWebView: false,
    },
  },
};

export default config;
