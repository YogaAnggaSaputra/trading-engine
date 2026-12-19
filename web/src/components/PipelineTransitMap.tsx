import React from 'react';
import type {
  CandidatePipelineTrace,
  ObservatorySnapshot,
  PipelineCycleTrace,
} from '../types/observatory';
import { humanizeCode } from '../lib/format';

export type StationId =
  | 's01_broad'
  | 's02_hygiene'
  | 's03_breadth'
  | 's04_quant'
  | 's05_rank'
  | 's06_strategy'
  | 's07_timing'
  | 's08_decision'
  | 's09_risk'
  | 's10_exec';

export interface StationMeta {
  id: StationId;
  code: string;
  label: string;
  sublabel: string;
  x: number;
}

export const PIPELINE_STATIONS: StationMeta[] = [
  { id: 's01_broad', code: '01', label: 'Universe', sublabel: '24h Tickers', x: 56 },
  { id: 's02_hygiene', code: '02', label: 'Hygiene', sublabel: 'Tier & Filter', x: 162 },
  { id: 's03_breadth', code: '03', label: 'Breadth', sublabel: 'BTC RS & Vol', x: 268 },
  { id: 's04_quant', code: '04', label: 'Deep Quant', sublabel: 'HMM & Flow', x: 374 },
  { id: 's05_rank', code: '05', label: 'Ranking', sublabel: 'Corr Dedup', x: 480 },
  { id: 's06_strategy', code: '06', label: 'Strategy', sublabel: 'Regime Match', x: 586 },
  { id: 's07_timing', code: '07', label: 'Timing', sublabel: 'Anti-FOMO', x: 692 },
  { id: 's08_decision', code: '08', label: 'Decision', sublabel: 'Bayesian Gate', x: 798 },
  { id: 's09_risk', code: '09', label: 'Risk & Size', sublabel: 'Kelly & Cap', x: 904 },
  { id: 's10_exec', code: '10', label: 'Guardian', sublabel: '11-Stage FSM', x: 1010 },
];

function terminalStationIndex(stage: string): number {
  switch (stage) {
    case 'freshness':
      return 2;
    case 'analysis':
      return 3;
    case 'strategy':
      return 5;
    case 'timing':
      return 6;
    case 'decision':
      return 7;
    case 'risk':
      return 8;
    case 'shadow':
    case 'execution':
    case 'entered':
      return 9;
    default:
      return 5;
  }
}

interface Props {
  snapshot: ObservatorySnapshot;
  selectedStation: StationId;
  onSelectStation: (id: StationId) => void;
  selectedCandidate: CandidatePipelineTrace | null;
  onClearCandidate: () => void;
}

export const PipelineTransitMap: React.FC<Props> = ({
  snapshot,
  selectedStation,
  onSelectStation,
  selectedCandidate,
  onClearCandidate,
}) => {
  const cycle: PipelineCycleTrace | null = snapshot.latest_cycle;
  const funnel = cycle?.funnel;
  const evals = cycle?.evaluations ?? [];

  const totalFilteredOut = funnel
    ? funnel.excluded_stable_or_fiat +
      funnel.excluded_non_trading +
      funnel.excluded_unaffordable_notional +
      funnel.excluded_low_volume_or_invalid +
      funnel.excluded_dead_or_flat +
      funnel.excluded_blowoff
    : 0;

  const skippedDeep = funnel
    ? funnel.skipped_quarantined + funnel.skipped_tradfi + funnel.skipped_size_infeasible
    : 0;

  const matchedStrategyCount = evals.filter((e) => e.matched_strategy !== null).length;
  const timingExecuteCount = evals.filter(
    (e) =>
      e.timing_verdict &&
      e.timing_verdict.toLowerCase().includes('execute'),
  ).length;
  const pullbackAddedCount = evals.filter(
    (e) =>
      e.timing_verdict &&
      e.timing_verdict.toLowerCase().includes('pullback'),
  ).length;
  const decisionEnterCount = evals.filter(
    (e) =>
      e.decision_action &&
      (e.decision_action.toLowerCase().includes('enter') ||
        e.decision_action.toLowerCase().includes('shadow')),
  ).length;
  const decisionWaitCount = evals.filter(
    (e) => e.decision_action && e.decision_action.toLowerCase() === 'wait',
  ).length;
  const riskApprovedCount = evals.filter((e) => e.risk_approved === true).length;
  const riskBlockedCount = evals.filter((e) => e.risk_approved === false).length;

  const stationCounts: Record<StationId, number> = {
    s01_broad: funnel?.total_tickers_fetched ?? snapshot.tracked_symbols.length,
    s02_hygiene: funnel?.candidates_selected ?? 0,
    s03_breadth: funnel?.breadth.liquid_universe_count ?? 0,
    s04_quant: funnel?.deep_pool_count ?? 0,
    s05_rank: funnel?.ranked_opportunities ?? 0,
    s06_strategy: matchedStrategyCount,
    s07_timing: timingExecuteCount,
    s08_decision: decisionEnterCount,
    s09_risk: riskApprovedCount,
    s10_exec: snapshot.active_positions.length,
  };

  const mainY = 104;
  const topLoopY = 38;
  const botBranchY = 178;

  const candMaxIdx = selectedCandidate
    ? terminalStationIndex(selectedCandidate.terminal_stage)
    : -1;
  const candSuccess =
    selectedCandidate &&
    (selectedCandidate.terminal_stage === 'entered' ||
      selectedCandidate.terminal_stage === 'shadow');
  const candPullback =
    selectedCandidate &&
    selectedCandidate.timing_verdict?.toLowerCase().includes('pullback');

  const routeColor = candSuccess
    ? '#2ec486'
    : candPullback
      ? '#eab34b'
      : '#f0645e';

  return (
    <div className="transit-stage-wrap">
      <svg
        className="transit-svg"
        viewBox="0 0 1120 222"
        role="img"
        aria-label="Autonomous 10-station trading pipeline transit diagram"
      >
        {/* Subtle horizontal alignment guide */}
        <line
          x1="30"
          y1={mainY}
          x2="1090"
          y2={mainY}
          stroke="rgba(224,236,250,0.06)"
          strokeWidth="1"
        />

        {/* Amber Interchange Loop: Pullback Watchlist (Station 07 -> top rail -> Station 06) */}
        <path
          d={`M 692 ${mainY} L 672 ${topLoopY} L 606 ${topLoopY} L 586 ${mainY}`}
          fill="none"
          stroke={
            candPullback
              ? '#e6a33e'
              : snapshot.pullback_watchlist.length > 0
                ? 'rgba(230,163,62,0.72)'
                : 'rgba(230,163,62,0.28)'
          }
          strokeWidth={candPullback ? 3.5 : 2.2}
          strokeLinejoin="miter"
        />
        <rect
          x="592"
          y="16"
          width="94"
          height="20"
          rx="2"
          fill="#141b26"
          stroke="rgba(234,179,75,0.45)"
          strokeWidth="1"
        />
        <text
          x="639"
          y="30"
          textAnchor="middle"
          fill="#f2c978"
          fontFamily="JetBrains Mono, monospace"
          fontSize="10"
          fontWeight="600"
        >
          WATCHLIST {snapshot.pullback_watchlist.length}
        </text>

        {/* 45-degree branch exit: Filtered Out (Station 02) */}
        <path
          d={`M 162 ${mainY} L 200 ${botBranchY} L 240 ${botBranchY}`}
          fill="none"
          stroke={totalFilteredOut > 0 ? 'rgba(232,84,78,0.52)' : 'rgba(224,236,250,0.14)'}
          strokeWidth="2"
        />
        <circle cx="240" cy={botBranchY} r="3.5" fill="#e8544e" />
        <text
          x="248"
          y={botBranchY - 4}
          fill="#b4c6dc"
          fontFamily="Public Sans, sans-serif"
          fontSize="10"
          fontWeight="600"
        >
          Filtered Out
        </text>
        <text
          x="248"
          y={botBranchY + 10}
          fill="#ff8e89"
          fontFamily="JetBrains Mono, monospace"
          fontSize="10"
        >
          {totalFilteredOut} pairs
        </text>

        {/* 45-degree branch exit: Quarantined / Infeasible (Station 04) */}
        <path
          d={`M 374 ${mainY} L 412 ${botBranchY} L 448 ${botBranchY}`}
          fill="none"
          stroke={skippedDeep > 0 ? 'rgba(230,163,62,0.55)' : 'rgba(224,236,250,0.14)'}
          strokeWidth="2"
        />
        <circle cx="448" cy={botBranchY} r="3.5" fill="#e6a33e" />
        <text
          x="456"
          y={botBranchY - 4}
          fill="#b4c6dc"
          fontFamily="Public Sans, sans-serif"
          fontSize="10"
          fontWeight="600"
        >
          Quarantined / Size
        </text>
        <text
          x="456"
          y={botBranchY + 10}
          fill="#f3c16e"
          fontFamily="JetBrains Mono, monospace"
          fontSize="10"
        >
          {skippedDeep} skipped
        </text>

        {/* 45-degree branch exit: WAIT / Rejected (Station 08) */}
        <path
          d={`M 798 ${mainY} L 832 ${botBranchY} L 856 ${botBranchY}`}
          fill="none"
          stroke={decisionWaitCount > 0 ? 'rgba(230,163,62,0.55)' : 'rgba(224,236,250,0.14)'}
          strokeWidth="2"
        />
        <circle cx="856" cy={botBranchY} r="3.5" fill="#e6a33e" />
        <text
          x="864"
          y={botBranchY - 4}
          fill="#b4c6dc"
          fontFamily="Public Sans, sans-serif"
          fontSize="10"
          fontWeight="600"
        >
          WAIT / Gate
        </text>
        <text
          x="864"
          y={botBranchY + 10}
          fill="#f3c16e"
          fontFamily="JetBrains Mono, monospace"
          fontSize="10"
        >
          {decisionWaitCount} wait · {riskBlockedCount} risk
        </text>

        {/* 45-degree branch exit: Closed -> Counterfactual & Adaptive Learning (Station 10) */}
        <path
          d={`M 1010 ${mainY} L 1044 ${topLoopY} L 1106 ${topLoopY}`}
          fill="none"
          stroke={
            snapshot.recent_trades.length > 0
              ? 'rgba(46,190,123,0.72)'
              : 'rgba(224,236,250,0.16)'
          }
          strokeWidth="2.2"
        />
        <circle cx="1106" cy={topLoopY} r="3.5" fill="#2ebe7b" />
        <text
          x="1096"
          y={topLoopY - 12}
          textAnchor="end"
          fill="#5ee0a0"
          fontFamily="Public Sans, sans-serif"
          fontSize="10"
          fontWeight="600"
        >
          Post-Trade Learning
        </text>
        <text
          x="1096"
          y={topLoopY + 14}
          textAnchor="end"
          fill="#849bb6"
          fontFamily="JetBrains Mono, monospace"
          fontSize="10"
        >
          {snapshot.performance.total_trades} closed · {snapshot.recent_counterfactuals.length} CF
        </text>

        {/* Main Cobalt Trunk Spine */}
        <line
          x1={PIPELINE_STATIONS[0].x}
          y1={mainY}
          x2={PIPELINE_STATIONS[PIPELINE_STATIONS.length - 1].x}
          y2={mainY}
          stroke={selectedCandidate ? 'rgba(91,164,245,0.28)' : '#5ba4f5'}
          strokeWidth={selectedCandidate ? 3 : 4}
          strokeLinecap="round"
        />

        {/* Emerald Execution Spine Segment (Station 09 -> 10 when positions or entries active) */}
        {!selectedCandidate && (snapshot.active_positions.length > 0 || (cycle?.entries_executed ?? 0) > 0) && (
          <line
            x1={PIPELINE_STATIONS[8].x}
            y1={mainY}
            x2={PIPELINE_STATIONS[9].x}
            y2={mainY}
            stroke="#2ec486"
            strokeWidth="4.5"
          />
        )}

        {/* Selected Candidate Traversed Route Overlay */}
        {selectedCandidate && candMaxIdx >= 0 && (
          <line
            x1={PIPELINE_STATIONS[0].x}
            y1={mainY}
            x2={PIPELINE_STATIONS[candMaxIdx].x}
            y2={mainY}
            stroke={routeColor}
            strokeWidth="4.5"
            strokeLinecap="round"
          />
        )}

        {/* 10 Enamel Stations */}
        {PIPELINE_STATIONS.map((st, idx) => {
          const isSelected = selectedStation === st.id;
          const count = stationCounts[st.id];
          const isOnCandidateRoute = selectedCandidate ? idx <= candMaxIdx : false;
          const isCandidateStop = selectedCandidate ? idx === candMaxIdx : false;

          let ringColor = '#5ba4f5';
          if (selectedCandidate) {
            if (isCandidateStop) ringColor = routeColor;
            else if (isOnCandidateRoute) ringColor = '#5ba4f5';
            else ringColor = 'rgba(193,205,220,0.25)';
          } else if (st.id === 's10_exec' && count > 0) {
            ringColor = '#2ec486';
          } else if (st.id === 's07_timing' && pullbackAddedCount > 0) {
            ringColor = '#eab34b';
          }

          return (
            <g
              key={st.id}
              className="transit-station"
              transform={`translate(${st.x}, ${mainY})`}
              onClick={() => onSelectStation(st.id)}
              role="button"
              tabIndex={0}
              onKeyDown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault();
                  onSelectStation(st.id);
                }
              }}
            >
              {/* Station count badge above node */}
              <rect
                x="-22"
                y="-40"
                width="44"
                height="20"
                rx="3"
                fill={isSelected ? '#1b2432' : '#10151e'}
                stroke={isSelected ? ringColor : 'rgba(214,224,238,0.16)'}
                strokeWidth={isSelected ? 1.5 : 1}
              />
              <text
                x="0"
                y="-26"
                textAnchor="middle"
                fill="#f2f5f9"
                fontFamily="JetBrains Mono, monospace"
                fontSize="11"
                fontWeight="600"
              >
                {count}
              </text>

              {/* Outer selection halo (crisp hairline, no glow) */}
              {isSelected && (
                <circle
                  r="15"
                  fill="none"
                  stroke={ringColor}
                  strokeWidth="1.25"
                  strokeDasharray="3 2"
                />
              )}

              {/* Station Interchange Ring */}
              <circle
                className="station-ring"
                r="10"
                fill={isCandidateStop ? ringColor : '#090c11'}
                stroke={ringColor}
                strokeWidth="2.5"
              />
              <text
                x="0"
                y="3.5"
                textAnchor="middle"
                fill={isCandidateStop ? '#090c11' : '#f2f5f9'}
                fontFamily="JetBrains Mono, monospace"
                fontSize="8.5"
                fontWeight="700"
              >
                {st.code}
              </text>

              {/* Station Labels */}
              <text
                x="0"
                y="26"
                textAnchor="middle"
                fill={isSelected ? '#ffffff' : '#d5e0ee'}
                fontFamily="Public Sans, sans-serif"
                fontSize="11"
                fontWeight="600"
              >
                {st.label}
              </text>
              <text
                x="0"
                y="40"
                textAnchor="middle"
                fill="#8e9fb5"
                fontFamily="Public Sans, sans-serif"
                fontSize="9.5"
              >
                {st.sublabel}
              </text>
            </g>
          );
        })}
      </svg>

      <div className="transit-legend">
        <div className="legend-items">
          <span className="legend-item">
            <span className="legend-swatch" style={{ background: '#4a94ec' }} />
            Active Scan Spine
          </span>
          <span className="legend-item">
            <span className="legend-swatch" style={{ background: '#2ebe7b' }} />
            Executed / Profit / Learned
          </span>
          <span className="legend-item">
            <span className="legend-swatch" style={{ background: '#e6a33e' }} />
            Pullback Loop / Wait Gate
          </span>
          <span className="legend-item">
            <span className="legend-swatch" style={{ background: '#e8544e' }} />
            Filtered / Blocked / Hard SL
          </span>
          {funnel && (
            <span className="mono" style={{ color: '#b4c6dc' }}>
              Breadth: {humanizeCode(funnel.breadth.breadth_regime)} · BTC 24h{' '}
              {funnel.breadth.btc_change_pct_24h >= 0 ? '+' : ''}
              {funnel.breadth.btc_change_pct_24h.toFixed(2)}%
            </span>
          )}
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
          {selectedCandidate ? (
            <>
              <span className="tag cobalt mono">
                Route: {selectedCandidate.symbol} → {selectedCandidate.terminal_stage.toUpperCase()}
              </span>
              <button type="button" className="btn" onClick={onClearCandidate}>
                Clear Symbol Route
              </button>
            </>
          ) : (
            <span>Click any station (01–10) or candidate row below to inspect its exact path</span>
          )}
        </div>
      </div>
    </div>
  );
};
