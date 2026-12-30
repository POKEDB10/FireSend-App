import { memo, useEffect, useMemo, useRef, useState } from 'react';
import AppIcon from '../components/AppIcon.jsx';
import { Button, IconButton } from '../components/ui/Button.jsx';
import { Select } from '../components/ui/Input.jsx';
import { Tab } from '../components/ui/Tabs.jsx';
import { handleTabListKeyDown } from '../utils/tabKeys.js';
import { useMedia } from '../hooks/useMedia.js';
import { useStatsStore } from '../stores/statsStore.js';
import { formatDateTime, formatRate, formatSize, unitBase } from '../utils/displayFormat.js';

const scopeKey = 'firesend.peakScope.v1';

const tabKey = 'firesend.statsTab.v1';
const WIDE = '(min-width: 1400px) and (min-height: 760px)';

const tabs = { recent: 'Recent transfers', servers: 'Servers', details: 'Details' };

function readTab() {
  try {
    const saved = localStorage.getItem(tabKey);
    return Object.hasOwn(tabs, saved) ? saved : 'recent';
  } catch {
    return 'recent';
  }
}

function readScope() {
  try {
    return localStorage.getItem(scopeKey) === 'all' ? 'all' : 'server';
  } catch {
    return 'server';
  }
}

function formatDuration(ms) {
  if (ms == null) return '-';
  if (ms > 0 && ms < 1000) return `${ms} ms`;
  const totalSeconds = Math.floor(ms / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) return `${hours}h ${minutes}m`;
  if (minutes > 0) return `${minutes}m ${seconds}s`;
  return `${seconds}s`;
}

function SpeedLabel({ name, speed = 0, peak }) {
  return (
    <span className={`fs-stats-rate fs-stats-rate--${name.toLowerCase()}`}>
      {name} {formatRate(speed)} <small>(peak {formatRate(peak)})</small>
    </span>
  );
}

/** The curves themselves. `data` has at least two points. */
function Curves({ data, start, end, top }) {
  const [hover, setHover] = useState(null);
  const x = (point) => ((point.timestamp - start) / (end - start)) * 100;
  const line = (key) => data.map((point, i) => `${i ? 'L' : 'M'}${x(point).toFixed(2)} ${(100 - (point[key] / top) * 100).toFixed(2)}`).join('');
  const near = hover == null ? null : data.reduce((best, point) => (Math.abs(x(point) - hover) < Math.abs(x(best) - hover) ? point : best));
  return (
    <div className="fs-stats-plot" onPointerLeave={() => setHover(null)}
      onPointerMove={(event) => {
        const box = event.currentTarget.getBoundingClientRect();
        setHover(((event.clientX - box.left) / box.width) * 100);
      }}>
      <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
        <path d={line('uploadSpeed')} stroke="var(--fs-text-dim)" />
        <path d={line('downloadSpeed')} stroke="var(--fs-accent-secondary)" />
      </svg>
      {near && (
        <div className="fs-stats-tooltip" style={x(near) < 50 ? { left: `${x(near)}%` } : { right: `${100 - x(near)}%` }}>
          {new Date(near.timestamp).toLocaleTimeString()}
          <div>Upload {formatRate(near.uploadSpeed)}</div>
          <div>Download {formatRate(near.downloadSpeed)}</div>
        </div>
      )}
    </div>
  );
}

export function withQuietGaps(points) {
  const result = [];
  for (const point of points) {
    const previous = result.at(-1);
    if (previous && point.timestamp - previous.timestamp > 2500) {
      result.push(
        { timestamp: previous.timestamp + 1000, uploadSpeed: 0, downloadSpeed: 0 },
        { timestamp: point.timestamp - 1000, uploadSpeed: 0, downloadSpeed: 0 },
      );
    }
    result.push(point);
  }
  return result;
}

const SpeedChart = memo(function SpeedChart({ latestSample }) {
  const samples = useStatsStore((state) => state.samples);
  const [scope, setScope] = useState(readScope);
  const serverId = useStatsStore((state) => state.serverId);
  const current = serverId && scope === 'server';
  const peakUpload = useStatsStore((state) => current ? state.peaks[serverId]?.upload ?? 0 : state.peakUpload);
  const peakDownload = useStatsStore((state) => current ? state.peaks[serverId]?.download ?? 0 : state.peakDownload);
  const MB = unitBase() ** 2;
  const end = latestSample?.timestamp ?? Date.now();
  const start = end - 60000;
  // The store collapses consecutive idle samples, so older points can remain in the array.
  const visible = samples.filter((point) => point.timestamp >= start);
  if (visible.length && end - visible.at(-1).timestamp > 2500) {
    visible.push({ timestamp: end, uploadSpeed: 0, downloadSpeed: 0 });
  }
  const data = withQuietGaps(visible);
  if (data.length === 1 && !data[0].downloadSpeed && !data[0].uploadSpeed) {
    data.unshift({ ...data[0], timestamp: start });
  }
  const max = Math.max(MB, ...data.map((point) => Math.max(point.downloadSpeed, point.uploadSpeed)));
  const top = Math.ceil(max / MB) * MB;

  return (
    <section className="fs-stats-speed-box" style={{ gridArea: 'speed' }}>
      <div className="fs-stats-speed">
        <h2>Speed, last 60 seconds</h2>
        {serverId && (
          <label>
            Peak of{' '}
            <Select variant="select" value={scope} onChange={(event) => {
              const value = event.target.value;
              setScope(value);
              try {
                localStorage.setItem(scopeKey, value);
              } catch {
                // The selection still works for this page.
              }
            }}>
              <option value="server">This server</option>
              <option value="all">All servers</option>
            </Select>
          </label>
        )}
        <SpeedLabel name="Download" speed={latestSample?.downloadSpeed} peak={peakDownload} />
        <SpeedLabel name="Upload" speed={latestSample?.uploadSpeed} peak={peakUpload} />
      </div>
      <div className="fs-stats-chart">
        <div className="fs-stats-axis-y">{[top, top / 2, 0].map((speed) => <span key={speed}>{formatRate(speed)}</span>)}</div>
        {data.length ? <Curves data={data} start={start} end={end} top={top} /> : (
          <div className="fs-stats-plot"><p>Upload and download speeds will appear here when files transfer.</p></div>
        )}
        <div className="fs-stats-axis-x"><span>60 s ago</span><span>30 s</span><span>now</span></div>
      </div>
    </section>
  );
});

function SummaryItem({ label, value, note, danger, title }) {
  return (
    <div className={danger ? 'fs-stats-failed' : undefined}>
      <dt>{label}{note && <small> {note}</small>}</dt>
      <dd title={title}>{value}</dd>
    </div>
  );
}

function Summary({ summary, latestSample }) {
  const note = 'since FireSend started';
  return (
    <dl className="fs-stats-summary" aria-label="Session summary">
      <SummaryItem label="Download now" value={formatRate(latestSample?.downloadSpeed ?? 0)} />
      <SummaryItem label="Upload now" value={formatRate(latestSample?.uploadSpeed ?? 0)} />
      <SummaryItem label="Downloaded" note={note} value={formatSize(summary.sessionDownloadBytes)} />
      <SummaryItem label="Uploaded" note={note} value={formatSize(summary.sessionUploadBytes)} />
      <SummaryItem label="Files finished" note={note} value={summary.sessionFilesTransferred.toLocaleString()} />
      {summary.queue.failed > 0 && <SummaryItem label="Failed" note="in queue" danger value={summary.queue.failed.toLocaleString()} />}
      {summary.sessionRelayBytes > 0 && <SummaryItem label="Copied between servers" value={formatSize(summary.sessionRelayBytes)} />}
    </dl>
  );
}

function Details({ sftp, summary, latestSample }) {
  const { connection, queue, workerHealth, system } = summary;
  const pool = workerHealth.pools?.find((item) => item.profileId === connection.profileId);
  const active = queue.running + queue.connecting + queue.finalizing;
  const queued = queue.queued + queue.retryWait;
  const cpu = latestSample?.cpuPercent ?? system?.cpuPercent;
  const used = latestSample?.usedMemoryBytes ?? system?.usedMemoryBytes;
  const total = latestSample?.totalMemoryBytes ?? system?.totalMemoryBytes;

  const server = [connection.username, connection.host].filter(Boolean).join('@');
  return (
    <div className="fs-stats-details">
      <div>
        {!connection.connected && <p className="fs-stats-empty">Not connected</p>}
        {connection.connected && (
          <dl>
            {server && <SummaryItem label="Server" value={server} title={server} />}
            {connection.port != null && <SummaryItem label="Port" value={connection.port} />}
            {pool && (
              <SummaryItem label="Connections open" value={pool.totalSessions + pool.russhHandles} />
            )}
            {connection.authMethod && <SummaryItem label="Sign-in" value={connection.authMethod} title={connection.authMethod} />}
            {sftp && connection.allowRemoteExec != null && <SummaryItem label="Remote commands" value={connection.allowRemoteExec ? 'Allowed' : 'Off'} />}
          </dl>
        )}
      </div>
      <dl>
        <SummaryItem label="Queue" value={`${active} active, ${queued} queued`} />
        {summary.sessionDurationMs != null && <SummaryItem label="Open for" value={formatDuration(summary.sessionDurationMs)} />}
        {cpu != null && <SummaryItem label="CPU" value={`${cpu.toFixed(1)}%`} />}
        {used != null && <SummaryItem label="Memory" value={total != null ? `${formatSize(used)} of ${formatSize(total)}` : formatSize(used)} />}
      </dl>
    </div>
  );
}

const columns = [
  ['profileName', 'Server'],
  ['uploadBytes', 'Uploaded'],
  ['downloadBytes', 'Downloaded'],
  ['relayBytes', 'Copied'],
  ['totalBytes', 'Total bytes'],
  ['filesTransferred', 'Files'],
  ['failedTransfers', 'Failed'],
  ['lastActivity', 'Last activity'],
];

function ProfilesTable({ profiles }) {
  const [sort, setSort] = useState({ key: 'totalBytes', descending: true });
  if (!profiles.length) {
    return <p className="fs-stats-empty">Each server you upload to or download from gets a row here with its totals.</p>;
  }
  const rows = profiles.map((profile) => ({
    ...profile,
    totalBytes: profile.uploadBytes + profile.downloadBytes + profile.relayBytes,
  }));
  const total = { profileName: 'Total' };
  for (const [key] of columns.slice(1)) {
    total[key] = rows.reduce((sum, row) => key === 'lastActivity' ? Math.max(sum, row[key]) : sum + row[key], 0);
  }
  const visible = columns.filter(([key]) => key !== 'relayBytes' || total.relayBytes > 0);
  rows.sort((a, b) => {
    const order = sort.key === 'profileName' ? a.profileName.localeCompare(b.profileName) : a[sort.key] - b[sort.key];
    return sort.descending ? -order : order;
  });

  function renderRow(profile) {
    return (
      <tr key={profile.profileId || profile.profileName}>
        <th scope="row" title={profile.profileName}>
          {profile.profileName}
          {profile.host && profile.host !== profile.profileName && <small title={profile.host}>{profile.host}</small>}
        </th>
        <td>{formatSize(profile.uploadBytes)}</td>
        <td>{formatSize(profile.downloadBytes)}</td>
        {total.relayBytes > 0 && <td>{formatSize(profile.relayBytes)}</td>}
        <td>{formatSize(profile.totalBytes)}</td>
        <td>{profile.filesTransferred.toLocaleString()}</td>
        <td className={profile.failedTransfers > 0 ? 'fs-danger' : undefined}>{profile.failedTransfers.toLocaleString()}</td>
        <td>{formatDateTime(profile.lastActivity)}</td>
      </tr>
    );
  }

  return (
    <table className="fs-stats-table" aria-label="Totals per server">
      <thead>
        <tr>
          {visible.map(([key, label]) => {
            const selected = sort.key === key;
            const descending = selected ? !sort.descending : key !== 'profileName';
            return (
              <th key={key} scope="col" aria-sort={selected ? (sort.descending ? 'descending' : 'ascending') : undefined}>
                <Button title={`Sort ${descending ? 'descending' : 'ascending'}`} onClick={() => setSort({ key, descending })}>
                  {label}
                </Button>
              </th>
            );
          })}
        </tr>
      </thead>
      <tbody>{rows.map(renderRow)}</tbody>
      <tfoot>{renderRow(total)}</tfoot>
    </table>
  );
}

const directions = { up: 'Upload', remote_url: 'URL upload', remote_copy: 'Copy', remote_relay: 'Relay' };

const FOLDER_KINDS = ['folder_upload_lazy', 'folder_download_lazy'];
const UNDER_WAY = ['running', 'connecting', 'finalizing', 'retry_wait'];

/** The files under way, a new list only when one of them changed. */
function underWay(transfers) {
  return transfers.filter((item) => UNDER_WAY.includes(item.status) && !FOLDER_KINDS.includes(item.batchKind)).slice(0, 50);
}

const LastTransfers = memo(function LastTransfers({ completedTransfers, running }) {
  const finished = useMemo(() => completedTransfers
    .filter((item) => item.status === 'completed' && !FOLDER_KINDS.includes(item.batchKind))
    .sort((a, b) => (b.completedAt ?? b.updatedAt) - (a.completedAt ?? a.updatedAt))
    .slice(0, 50), [completedTransfers]);
  const recent = useMemo(() => {
    const over = new Set(finished.map((item) => item.id));
    return [...running.filter((item) => !over.has(item.id)), ...finished].slice(0, 50);
  }, [finished, running]);
  if (!recent.length) return <p className="fs-stats-empty">No completed transfers yet.</p>;

  return (
      <table className="fs-stats-table" aria-label="Recent transfers">
        <thead>
          <tr>
            <th>Name</th>
            <th className="fs-stats-direction">Direction</th>
            <th>Size</th>
            <th>Took</th>
            <th>Speed</th>
            <th>Finished at</th>
          </tr>
        </thead>
        <tbody>
          {recent.map((item) => (
            <tr key={item.id}>
              <th scope="row" title={item.relativePath || item.name}>{item.name || item.relativePath}</th>
              <td className="fs-stats-direction">{directions[item.direction] ?? 'Download'}</td>
              {item.status === 'completed' ? (
                <>
                  <td>{formatSize(item.size)}</td>
                  <td>{formatDuration(item.durationMs)}</td>
                  <td>{item.durationMs > 0 ? formatRate(item.size * 1000 / item.durationMs) : '-'}</td>
                  <td>{formatDateTime(item.completedAt ?? item.updatedAt)}</td>
                </>
              ) : (
                <>
                  <td>{formatSize(item.done ?? 0)} of {formatSize(item.size)}</td>
                  <td>-</td>
                  <td>{formatRate(item.speed ?? 0)}</td>
                  <td>{item.size > 0 ? `${Math.floor(Math.min(1, (item.done ?? 0) / item.size) * 100)}% done` : 'Under way'}</td>
                </>
              )}
            </tr>
          ))}
        </tbody>
      </table>
  );
});

const NONE = [];

export default function StatsPage({ sftp = true, client, onBack, transfers = NONE, completedTransfers = NONE }) {
  const latestSample = useStatsStore((state) => state.latestSample);
  const [tab, setTab] = useState(readTab);
  const wide = useMedia(WIDE);
  const [summary, setSummary] = useState(null);
  const [error, setError] = useState('');
  // The rows change ten times a second; this page takes them once a second, with the sample.
  const [running, setRunning] = useState(() => underWay(transfers));
  const transfersRef = useRef(transfers);
  useEffect(() => { transfersRef.current = transfers; });

  function selectTab(key) {
    setTab(key);
    try {
      localStorage.setItem(tabKey, key);
    } catch {
      // The selection still works for this page.
    }
  }

  useEffect(() => {
    let disposed = false;
    let busy = false;
    let active = false;
    let last = 0;
    let pause = 0;
    async function loadSummary() {
      if (busy || document.visibilityState === 'hidden') return;
      busy = true;
      const from = Date.now();
      try {
        const payload = await client.stats.summary();
        if (disposed) return;
        setSummary(payload);
        setError('');
      } catch (err) {
        if (!disposed) setError(String(err?.message || err));
      } finally {
        busy = false;
        last = Date.now();
        // A very long history takes time to add up: never more than a twentieth of the time.
        pause = Math.max(900, 20 * (last - from));
      }
    }
    loadSummary();
    const interval = setInterval(() => { if (Date.now() - last >= Math.min(pause, 60000)) loadSummary(); }, 4000);
    // While files move the totals come with every sample, and once more after the last file.
    const unsubscribe = useStatsStore.subscribe(({ latestSample: sample }, before) => {
      if (!sample || sample === before.latestSample) return;
      setRunning((old) => {
        const next = underWay(transfersRef.current);
        return next.length === old.length && next.every((item, i) => item === old[i]) ? old : next;
      });
      const was = active;
      active = sample.activeTransfers + sample.queuedTransfers + sample.activeDeleteJobs > 0;
      if ((active || was) && Date.now() - last >= pause) loadSummary();
    });
    return () => {
      disposed = true;
      clearInterval(interval);
      unsubscribe();
    };
  }, [client]);

  const parts = {
    recent: <LastTransfers completedTransfers={completedTransfers} running={running} />,
    servers: summary && <ProfilesTable profiles={summary.profiles} />,
    details: summary && <Details sftp={sftp} summary={summary} latestSample={latestSample} />,
  };

  return (
    <div className="fs-stats-page">
      <header className="fs-page-header">
        <h1>Stats</h1>
        <span className="fs-spacer" />
        <IconButton variant="icon" onClick={onBack} title="Close Stats (Esc)" aria-label="Back to Workbench (Esc)">
          <AppIcon name="close" size={14} />
        </IconButton>
      </header>
      <div className={`fs-stats-body${wide ? ' fs-stats-body--wide' : ''}`}>
        {error && <p className="fs-stats-error" role="alert">{error}</p>}
        {summary && <Summary summary={summary} latestSample={latestSample} />}
        <SpeedChart latestSample={latestSample} />
        {wide && Object.entries(tabs).map(([key, label]) => (
          <section key={key} className="fs-stats-box" aria-label={label} style={{ gridArea: key }}>
            <h2>{label}</h2>
            <div>{parts[key]}</div>
          </section>
        ))}
        {!wide && <><div className="fs-stats-tabs" role="tablist" aria-label="Stats" onKeyDown={handleTabListKeyDown}>
          {Object.entries(tabs).map(([key, label]) => (
            <Tab key={key} variant="dock" active={tab === key} role="tab" id={`stats-${key}`}
              aria-selected={tab === key} aria-controls="stats-panel" tabIndex={tab === key ? 0 : -1}
              onClick={() => selectTab(key)}>
              {label}
            </Tab>
          ))}
        </div>
        <div className="fs-stats-panel" id="stats-panel" role="tabpanel" aria-labelledby={`stats-${tab}`} tabIndex={0} key={tab}>
          {parts[tab]}
        </div></>}
      </div>
    </div>
  );
}
