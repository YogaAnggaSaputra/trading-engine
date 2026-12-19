import type { LifecycleStage } from '../types/observatory';

export type Lang = 'id' | 'en';

export function tr(lang: Lang, idText: string, enText: string): string {
  return lang === 'id' ? idText : enText;
}

export function translateReasonCode(code: string | null | undefined, lang: Lang): string {
  if (!code) return '—';
  const map: Record<string, [string, string]> = {
    HIGH_UNCERTAINTY_WAIT: ['Keyakinan belum cukup (Uncertainty tinggi)', 'Uncertainty above entry gate'],
    INSUFFICIENT_RR: ['Rasio Profit:Risiko (R:R) di bawah minimum', 'Net R:R below policy minimum'],
    WAIT_FOR_PULLBACK: ['Menunggu harga pullback ke zona ideal', 'Waiting for pullback to ideal zone'],
    ANTI_FOMO_REJECT: ['Anti-FOMO: harga sudah terlalu melambung', 'Anti-FOMO: price overextended'],
    NO_VALID_SIGNAL: ['Belum ada strategi cocok untuk kondisi pasar', 'No strategy matched current regime'],
    FEE_DRAG_TOO_HIGH: ['SL terlalu sempit — biaya fee makan >18% dari 1R', 'SL too tight — fees consume >18% of 1R'],
    PRE_FUNDING_COST_WAIT: ['Menunda entry — funding mahal < 15 menit lagi', 'Deferred — expensive funding within 15m'],
    HIDDEN_COST_TOO_HIGH: ['Biaya total (fee+spread+slippage+funding) terlalu mahal', 'All-in execution cost too high'],
    SPREAD_WIDENED_WAIT: ['Spread orderbook melebar tidak normal', 'Orderbook spread abnormally wide'],
    SYMBOL_IN_COOLDOWN: ['Pair sedang cooldown anti-whipsaw pasca tutup posisi', 'Symbol in post-exit anti-whipsaw cooldown'],
    RISK_GATEWAY_REJECTED: ['Ditolak Gerbang Risiko (sizing/margin/limit)', 'Blocked by Risk Gateway (sizing/margin/limit)'],
    MODE_BLOCKS_ENTRY: ['Mode operasional saat ini menahan entry baru', 'Current operational mode pauses new entries'],
    TRAP_OR_SHOCK_REJECT: ['Terdeteksi jebakan harga (trap) atau shock pasar', 'Trap or market shock blocked entry'],
    SIGNAL_EXPIRED: ['Sinyal kedaluwarsa melewati batas waktu (TTL)', 'Signal expired past half-life TTL'],
    FUSED_SCORE_BELOW_THRESHOLD: ['Skor gabungan bukti belum memenuhi ambang minimum', 'Fused evidence score below threshold'],
    STRATEGY_SUSPENDED_DECAY: ['Strategi dihentikan sementara karena performa menurun', 'Strategy suspended due to decay'],
    GRADE_B_BLOCKED_IN_CAUTIOUS_MODE: ['Setup Grade B ditahan saat mode Selektif/Defensif (khusus Grade A)', 'Grade B probe deferred in Selective/Defensive mode (Grade A only)'],
    APPROVED_FOR_RISK_GATEWAY: ['Lolos keputusan — diteruskan ke Gerbang Risiko', 'Approved — forwarded to Risk Gateway'],
    SHADOW_VIRTUAL_OPENED: ['Posisi virtual Shadow dibuka pada harga live', 'Shadow virtual position opened on live feed'],
    SHADOW_SIGNAL_SIMULATED: ['Sinyal Shadow disimulasikan', 'Shadow signal simulated'],
  };
  const hit = map[code];
  if (hit) return lang === 'id' ? hit[0] : hit[1];
  return code.replace(/_/g, ' ').toLowerCase().replace(/\b\w/g, (c) => c.toUpperCase());
}

export function translateOperationalMode(mode: string | undefined, lang: Lang): string {
  const m = (mode ?? '').toLowerCase();
  const map: Record<string, [string, string]> = {
    opportunity: ['Normal (Peluang)', 'Opportunity'],
    selective: ['Selektif', 'Selective'],
    defensive: ['Defensif', 'Defensive'],
    capital_preservation: ['Lindungi Modal', 'Capital Preservation'],
    emergency: ['Darurat (Berhenti)', 'Emergency'],
    recovery: ['Pemulihan', 'Recovery'],
    observation: ['Observasi (Pantau)', 'Observation'],
  };
  const hit = map[m];
  return hit ? (lang === 'id' ? hit[0] : hit[1]) : mode ?? '—';
}

export function translateLifecycleStage(stage: LifecycleStage, lang: Lang): { short: string; desc: string } {
  const map: Record<LifecycleStage, { id: [string, string]; en: [string, string] }> = {
    pre_entry: { id: ['Pra-Masuk', 'Evaluasi kandidat sebelum order'], en: ['Pre-Entry', 'Evaluating candidate before entry'] },
    entry_timing: { id: ['Timing', 'Validasi anti-FOMO & pullback'], en: ['Timing', 'Anti-FOMO & pullback validation'] },
    execution: { id: ['Eksekusi', 'Mengirim order & memasang Hard SL'], en: ['Exec', 'Routing order & installing Hard SL'] },
    post_entry: { id: ['Terbuka', 'Posisi aktif dengan Hard SL di exchange'], en: ['Open', 'Position active with exchange Hard SL'] },
    pre_tp: { id: ['Menuju TP', 'Memantau Break-Even 0.7R, Trailing & TP1'], en: ['Pre-TP', 'Monitoring 0.7R BE, Trailing & TP1'] },
    at_tp: { id: ['Kena TP', 'Menilai lanjut tren atau panen profit'], en: ['At TP', 'Evaluating continuation vs harvest'] },
    post_tp: { id: ['Pasca-TP', 'Sebagian profit terkunci, sisa di-trailing'], en: ['Post-TP', 'Partial profit locked, runner trailing'] },
    pre_sl: { id: ['Dekat SL', 'Harga mendekati batas pengaman Hard SL'], en: ['Pre-SL', 'Price approaching protective stop'] },
    exit: { id: ['Tutup', 'Menutup sisa posisi via reduce-only'], en: ['Exit', 'Closing remaining size reduce-only'] },
    post_exit: { id: ['Pasca-Tutup', 'Membersihkan order & rekonsiliasi saldo'], en: ['Post-Exit', 'Cleaning orders & syncing wallet'] },
    post_trade: { id: ['Belajar', 'Mencatat statistik & evaluasi pasca-trade'], en: ['Learn', 'Recording stats & post-trade learning'] },
  };
  const entry = map[stage] ?? map.post_entry;
  const pair = lang === 'id' ? entry.id : entry.en;
  return { short: pair[0], desc: pair[1] };
}

export function translateBreadthRegime(regime: string | undefined, lang: Lang): string {
  const r = (regime ?? '').toLowerCase();
  const map: Record<string, [string, string]> = {
    risk_on_broad: ['Risk-On Luas (Altcoin Kuat)', 'Broad Risk-On'],
    selective_rotation: ['Rotasi Selektif', 'Selective Rotation'],
    btc_dominance: ['Dominasi BTC', 'BTC Dominance'],
    risk_off_stress: ['Risk-Off / Tekanan Pasar', 'Risk-Off Stress'],
  };
  const hit = map[r];
  return hit ? (lang === 'id' ? hit[0] : hit[1]) : regime ?? '—';
}

export const METRIC_TIPS: Record<string, { id: string; en: string }> = {
  uncertainty: {
    id: 'Skor keraguan model (0–100%). Makin rendah makin yakin. Entry hanya dibuka jika di bawah ambang batas (mis. 50%).',
    en: 'Model ambiguity score (0–100%). Lower means higher conviction; entries require uncertainty below the configured cap.',
  },
  rr: {
    id: 'Risk-to-Reward bersih: perbandingan target profit terhadap risiko Stop Loss setelah memperhitungkan biaya.',
    en: 'Expected net Risk-to-Reward ratio comparing profit target against Stop Loss distance after costs.',
  },
  hard_sl: {
    id: 'Stop Loss mutlak yang terpasang langsung di server Binance (MARK_PRICE). Boleh makin ketat, tidak pernah boleh dilonggarkan.',
    en: 'Immutable exchange-side Hard Stop Loss (MARK_PRICE trigger). Can only tighten monotonically, never widen.',
  },
  tier: {
    id: 'Profil modal otomatis (Nano $5–$15 sampai Institutional $5k+) yang menyesuaikan leverage, max posisi, dan jadwal TP secara otomatis.',
    en: 'Auto-detected capital tier adapting leverage, max open positions, reserve, and partial TP staging to live wallet balance.',
  },
  brier: {
    id: 'Akurasi probabilitas prediksi (skala 0–1). < 0.20 bagus, 0.25 setara tebak koin, > 0.30 perlu koreksi kalibrasi.',
    en: 'Probability calibration error (0–1). < 0.20 is strong, 0.25 is coin-flip baseline, > 0.30 indicates miscalibration.',
  },
  dsr: {
    id: 'Deflated Sharpe Ratio p-value: menghukum hasil backtest yang terlihat bagus hanya karena mencoba banyak kombinasi parameter.',
    en: 'Deflated Sharpe Ratio p-value penalizing strategy results that may come from multiple-testing bias.',
  },
  rate_limit: {
    id: 'Pemakaian kuota API Binance per menit. Sistem mencadangkan kuota P0 khusus agar Hard SL & exit darurat tidak pernah terblokir.',
    en: 'Binance Futures 1-minute API weight usage. P0 weight is permanently reserved so Hard SL and emergency exits are never throttled.',
  },
  funding: {
    id: 'Biaya pendanaan 8 jam perpetual futures. Positif = Long bayar ke Short; Negatif = Short bayar ke Long.',
    en: 'Perpetual 8-hour funding rate. Positive = Longs pay Shorts; Negative = Shorts pay Longs.',
  },
  pullback: {
    id: 'Daftar pantau sinyal bagus yang belum di-entry karena harga agak jauh dari VWAP/support; otomatis masuk saat retest terkonfirmasi.',
    en: 'Deferred setups waiting for a confirmed closed-bar pullback/VWAP retest before their half-life TTL expires.',
  },
  liquidation: {
    id: 'Estimasi harga likuidasi pada mode Isolated Margin. Sistem menjamin Hard SL selalu terpicu jauh sebelum harga likuidasi.',
    en: 'Estimated Isolated Margin liquidation level. Risk sizing guarantees Hard SL always sits far ahead of liquidation.',
  },
};

export function fmtUptime(secs: number | undefined, lang: Lang): string {
  if (secs === undefined || !Number.isFinite(secs)) return '—';
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d > 0) return lang === 'id' ? `${d}h ${h}j ${m}m` : `${d}d ${h}h ${m}m`;
  if (h > 0) return lang === 'id' ? `${h}j ${m}m` : `${h}h ${m}m`;
  return `${m}m ${secs % 60}s`;
}

export function fmtCountdown(iso: string | null | undefined, lang: Lang): string {
  if (!iso) return '—';
  const diffSec = Math.floor((new Date(iso).getTime() - Date.now()) / 1000);
  if (!Number.isFinite(diffSec)) return '—';
  if (diffSec <= 0) return lang === 'id' ? 'Segera' : 'Now';
  const h = Math.floor(diffSec / 3600);
  const m = Math.floor((diffSec % 3600) / 60);
  const s = diffSec % 60;
  if (h > 0) return `${h}h ${m}m`;
  return `${m}m ${s}s`;
}
