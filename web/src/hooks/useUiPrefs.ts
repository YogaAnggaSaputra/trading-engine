import { useCallback, useEffect, useState } from 'react';
import type { Lang } from '../lib/i18n';

export type DensityMode = 'simple' | 'pro';

const LANG_KEY = 'obs_ui_lang_v1';
const MODE_KEY = 'obs_ui_density_v1';
const SOUND_KEY = 'obs_ui_sound_v1';

export interface UiPrefs {
  lang: Lang;
  density: DensityMode;
  soundAlerts: boolean;
  setLang: (l: Lang) => void;
  toggleLang: () => void;
  setDensity: (d: DensityMode) => void;
  toggleDensity: () => void;
  toggleSoundAlerts: () => void;
}

export function useUiPrefs(): UiPrefs {
  const [lang, setLangState] = useState<Lang>(() => {
    try {
      const saved = window.localStorage.getItem(LANG_KEY);
      return saved === 'en' ? 'en' : 'id';
    } catch {
      return 'id';
    }
  });

  const [density, setDensityState] = useState<DensityMode>(() => {
    try {
      const saved = window.localStorage.getItem(MODE_KEY);
      return saved === 'pro' ? 'pro' : 'simple';
    } catch {
      return 'simple';
    }
  });

  const [soundAlerts, setSoundAlerts] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem(SOUND_KEY) === '1';
    } catch {
      return false;
    }
  });

  useEffect(() => {
    try {
      window.localStorage.setItem(LANG_KEY, lang);
      document.documentElement.lang = lang;
    } catch {
      // ignore private browsing
    }
  }, [lang]);

  useEffect(() => {
    try {
      window.localStorage.setItem(MODE_KEY, density);
    } catch {
      // ignore
    }
  }, [density]);

  useEffect(() => {
    try {
      window.localStorage.setItem(SOUND_KEY, soundAlerts ? '1' : '0');
    } catch {
      // ignore
    }
  }, [soundAlerts]);

  const setLang = useCallback((l: Lang) => setLangState(l), []);
  const toggleLang = useCallback(() => setLangState((prev) => (prev === 'id' ? 'en' : 'id')), []);
  const setDensity = useCallback((d: DensityMode) => setDensityState(d), []);
  const toggleDensity = useCallback(
    () => setDensityState((prev) => (prev === 'simple' ? 'pro' : 'simple')),
    [],
  );
  const toggleSoundAlerts = useCallback(() => setSoundAlerts((prev) => !prev), []);

  return {
    lang,
    density,
    soundAlerts,
    setLang,
    toggleLang,
    setDensity,
    toggleDensity,
    toggleSoundAlerts,
  };
}
