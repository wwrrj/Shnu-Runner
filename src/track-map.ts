export interface TrackPoint {
  lat: number;
  lng: number;
  timestamp: number;
  speed: number;
  cadence: number;
}

export interface TrackCheckpoint {
  id: string;
  name: string;
  lat: number;
  lng: number;
  timestamp: number;
}

export interface SimulationTrack {
  synthetic: boolean;
  coordinateSystem: string;
  totalDistanceM: number;
  totalDurationS: number;
  entryElapsedMs: number;
  checkpoints: TrackCheckpoint[];
  nodes: TrackPoint[];
}

interface Point { x: number; y: number }
interface Bounds { x: number; y: number; width: number; height: number }
const ZOOM = 18;
const TILE_SIZE = 256;
const RADIUS = 6371008.8;

// OSM 使用 WGS84；本地样例使用 GCJ-02。只转换显示坐标，不改原始轨迹数据。
export function gcjToWgs(lat: number, lng: number): [number, number] {
  if (lng < 73.66 || lng > 135.05 || lat < 3.86 || lat > 53.55) return [lat, lng];
  let wl = lat;
  let wg = lng;
  for (let i = 0; i < 12; i++) {
    const x = wg - 105;
    const y = wl - 35;
    let dl = -100 + 2 * x + 3 * y + .2 * y * y + .1 * x * y + .2 * Math.sqrt(Math.abs(x));
    let dg = 300 + x + 2 * y + .1 * x * x + .1 * x * y + .1 * Math.sqrt(Math.abs(x));
    const a = (20 * Math.sin(6 * x * Math.PI) + 20 * Math.sin(2 * x * Math.PI)) * 2 / 3;
    dl += a + (20 * Math.sin(y * Math.PI) + 40 * Math.sin(y / 3 * Math.PI)) * 2 / 3
      + (160 * Math.sin(y / 12 * Math.PI) + 320 * Math.sin(y * Math.PI / 30)) * 2 / 3;
    dg += a + (20 * Math.sin(x * Math.PI) + 40 * Math.sin(x / 3 * Math.PI)) * 2 / 3
      + (150 * Math.sin(x / 12 * Math.PI) + 300 * Math.sin(x / 30 * Math.PI)) * 2 / 3;
    const rad = wl * Math.PI / 180;
    const magic = 1 - .00669342162296594323 * Math.sin(rad) ** 2;
    const root = Math.sqrt(magic);
    dl *= 180 / ((6378245 * (1 - .00669342162296594323)) / (magic * root) * Math.PI);
    dg *= 180 / (6378245 / root * Math.cos(rad) * Math.PI);
    wl += lat - (wl + dl);
    wg += lng - (wg + dg);
  }
  return [wl, wg];
}

function project(lat: number, lng: number): Point {
  const [wl, wg] = gcjToWgs(lat, lng);
  const n = TILE_SIZE * 2 ** ZOOM;
  const sin = Math.sin(wl * Math.PI / 180);
  return { x: (wg + 180) / 360 * n, y: (.5 - Math.log((1 + sin) / (1 - sin)) / (4 * Math.PI)) * n };
}

function meters(a: TrackPoint, b: TrackPoint): number {
  const rad = Math.PI / 180;
  const h = Math.sin((b.lat - a.lat) * rad / 2) ** 2
    + Math.cos(a.lat * rad) * Math.cos(b.lat * rad) * Math.sin((b.lng - a.lng) * rad / 2) ** 2;
  return RADIUS * 2 * Math.asin(Math.min(1, Math.sqrt(h)));
}

function escapeText(text: string): string {
  return text.replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);
}

export function validateSimulationTrack(track: SimulationTrack): void {
  if (track.synthetic !== true) throw new Error("仅接受明确标识为合成数据的本地路线");
  if (!Array.isArray(track.nodes) || track.nodes.length < 2 || track.nodes.length > 100000) throw new Error("本地路线点数无效");
  if (!Number.isFinite(track.totalDurationS) || track.totalDurationS <= 0) throw new Error("本地路线时长无效");
  for (let i = 0; i < track.nodes.length; i++) {
    const p = track.nodes[i];
    if (![p.lat, p.lng, p.timestamp, p.speed, p.cadence].every(Number.isFinite)
      || Math.abs(p.lat) > 90 || Math.abs(p.lng) > 180 || p.speed < 0 || p.cadence < 0
      || (i > 0 && p.timestamp <= track.nodes[i - 1].timestamp)) throw new Error("本地路线坐标或时间戳无效");
  }
  const start = track.nodes[0].timestamp;
  const end = track.nodes[track.nodes.length - 1].timestamp;
  if (Math.abs(end - start - track.totalDurationS * 1000) > 1) throw new Error("本地路线时长与时间戳不一致");
  if (!Number.isFinite(track.entryElapsedMs) || track.entryElapsedMs < 0 || track.entryElapsedMs > end - start) throw new Error("本地路线入场时间无效");
  if (!Array.isArray(track.checkpoints) || track.checkpoints.length !== 4) throw new Error("本地路线打卡点不完整");
  for (let i = 0; i < track.checkpoints.length; i++) {
    const cp = track.checkpoints[i];
    if (cp.id !== `P${i + 1}` || typeof cp.name !== "string" || ![cp.lat, cp.lng, cp.timestamp].every(Number.isFinite)
      || Math.abs(cp.lat) > 90 || Math.abs(cp.lng) > 180 || cp.timestamp < start || cp.timestamp > end
      || (i > 0 && cp.timestamp <= track.checkpoints[i - 1].timestamp)) throw new Error("本地路线打卡点时间无效");
  }
}

interface TrackCache { projected: Point[]; cumulative: number[] }
const trackCache = new WeakMap<SimulationTrack, TrackCache>();
function prepare(track: SimulationTrack): TrackCache {
  const cached = trackCache.get(track);
  if (cached) return cached;
  validateSimulationTrack(track);
  const cumulative = [0];
  for (let i = 1; i < track.nodes.length; i++) cumulative.push(cumulative[i - 1] + meters(track.nodes[i - 1], track.nodes[i]));
  const value = { projected: track.nodes.map(p => project(p.lat, p.lng)), cumulative };
  trackCache.set(track, value);
  return value;
}

// 二分时间戳 + 区间内插值。加速只影响播放时钟，显示的速度/步频仍是源数据。
export function playbackSnapshot(track: SimulationTrack, elapsedMs: number) {
  const { cumulative } = prepare(track);
  const nodes = track.nodes;
  const elapsed = Math.max(0, Math.min(track.totalDurationS * 1000, Number.isFinite(elapsedMs) ? elapsedMs : 0));
  const target = nodes[0].timestamp + elapsed;
  let lo = 0;
  let hi = nodes.length - 1;
  while (lo + 1 < hi) {
    const mid = (lo + hi) >> 1;
    if (nodes[mid].timestamp <= target) lo = mid; else hi = mid;
  }
  const a = nodes[lo];
  const b = nodes[lo + 1];
  const fraction = Math.min(1, Math.max(0, (target - a.timestamp) / (b.timestamp - a.timestamp)));
  const current: TrackPoint = {
    lat: a.lat + (b.lat - a.lat) * fraction, lng: a.lng + (b.lng - a.lng) * fraction,
    timestamp: target, speed: a.speed + (b.speed - a.speed) * fraction,
    cadence: a.cadence + (b.cadence - a.cadence) * fraction,
  };
  return {
    current, index: lo, elapsedMs: elapsed,
    distanceM: cumulative[lo] + (cumulative[lo + 1] - cumulative[lo]) * fraction,
    progress: elapsed / (track.totalDurationS * 1000),
    checkpointPassed: track.checkpoints.map(cp => cp.timestamp <= target),
  };
}

function boundsFor(points: Point[], pad: number): Bounds {
  const xs = points.map(p => p.x), ys = points.map(p => p.y);
  const x = Math.min(...xs) - pad, y = Math.min(...ys) - pad;
  return { x, y, width: Math.max(160, Math.max(...xs) + pad - x), height: Math.max(160, Math.max(...ys) + pad - y) };
}
function viewBox(b: Bounds): string { return `${b.x} ${b.y} ${b.width} ${b.height}`; }
function path(points: Point[]): string {
  return points.map((p, i) => `${i ? "L" : "M"}${p.x.toFixed(2)},${p.y.toFixed(2)}`).join(" ");
}
interface MapState {
  track: SimulationTrack;
  svg: SVGSVGElement;
  done: SVGPathElement;
  remain: SVGPathElement;
  current: SVGCircleElement[];
  checkpoints: SVGGElement[];
  fullBounds: Bounds;
  trackBounds: Bounds;
}
const mapStates = new WeakMap<HTMLElement, MapState>();

export function renderSimulationMap(container: HTMLElement, track: SimulationTrack, elapsedMs: number) {
  const cache = prepare(track);
  let state = mapStates.get(container);
  if (!state || state.track !== track || !container.contains(state.svg)) {
    const fullBounds = boundsFor([...cache.projected, ...track.checkpoints.map(cp => project(cp.lat, cp.lng))], 52);
    const trackPoints = cache.projected.filter((_, i) => track.nodes[i].timestamp >= track.nodes[0].timestamp + track.entryElapsedMs);
    const trackBounds = boundsFor(trackPoints, 40);
    const images: string[] = [];
    for (let x = Math.floor(fullBounds.x / 256); x <= Math.floor((fullBounds.x + fullBounds.width) / 256); x++) {
      for (let y = Math.floor(fullBounds.y / 256); y <= Math.floor((fullBounds.y + fullBounds.height) / 256); y++) {
        images.push(`<image x="${x * 256}" y="${y * 256}" width="256" height="256" href="https://tile.openstreetmap.org/${ZOOM}/${x}/${y}.png" />`);
      }
    }
    const checkpoints = track.checkpoints.map(cp => {
      const p = project(cp.lat, cp.lng);
      return `<g class="track-checkpoint"><circle cx="${p.x}" cy="${p.y}" r="7"/><text x="${p.x + 12}" y="${p.y - 10}">${escapeText(cp.id)} ${escapeText(cp.name)}</text></g>`;
    }).join("");
    container.innerHTML = `
      <div class="track-map-stage" role="img" aria-label="本地合成路线：灰色为剩余，橙色为已完成，蓝点为当前位置">
        <svg class="track-overlay" viewBox="${viewBox(fullBounds)}" preserveAspectRatio="xMidYMid meet" aria-hidden="true">
          <g class="track-tiles">${images.join("")}</g>
          <path class="track-route-outline" d="${path(cache.projected)}"/>
          <path class="track-route-remain"/><path class="track-route-done"/>
          ${checkpoints}<circle class="track-current-halo" r="13"/><circle class="track-current" r="6"/>
        </svg>
        <div class="track-view-controls"><button type="button" data-map-view="full" aria-pressed="true">全程</button><button type="button" data-map-view="track" aria-pressed="false">操场</button></div>
        <span class="track-map-label">合成位置 · 本地回放</span>
        <span class="track-tile-warning" hidden>底图暂不可用，路线回放仍可继续</span>
        <a class="track-map-attribution" href="https://www.openstreetmap.org/copyright" target="_blank" rel="noreferrer">© OpenStreetMap contributors</a>
      </div>
      <div class="track-legend"><span><i class="done"></i>已完成</span><span><i class="remain"></i>剩余路线</span><span><i class="current"></i>模拟位置</span></div>
      <div class="track-progress-row"><div class="track-progress"><span></span></div><span class="track-percent num">0%</span></div>
      <div class="track-stats">
        <div><span>已跑距离</span><strong class="track-distance num">0.00 km</strong></div>
        <div><span>速度</span><strong class="track-speed num">0.0 m/s</strong></div>
        <div><span>步频</span><strong class="track-cadence num">0 SPM</strong></div>
      </div>`;
    state = {
      track, svg: container.querySelector("svg")!, done: container.querySelector(".track-route-done")!,
      remain: container.querySelector(".track-route-remain")!, current: [...container.querySelectorAll<SVGCircleElement>(".track-current, .track-current-halo")],
      checkpoints: [...container.querySelectorAll<SVGGElement>(".track-checkpoint")], fullBounds, trackBounds,
    };
    mapStates.set(container, state);
    for (const image of container.querySelectorAll("image")) {
      image.addEventListener("error", () => { container.querySelector<HTMLElement>(".track-tile-warning")!.hidden = false; }, { once: true });
    }
    const currentState = state;
    for (const button of container.querySelectorAll<HTMLButtonElement>("[data-map-view]")) {
      button.addEventListener("click", () => {
        currentState.svg.setAttribute("viewBox", viewBox(button.dataset.mapView === "track" ? currentState.trackBounds : currentState.fullBounds));
        for (const item of container.querySelectorAll("[data-map-view]")) item.setAttribute("aria-pressed", String(item === button));
      });
    }
  }
  const snapshot = playbackSnapshot(track, elapsedMs);
  const current = project(snapshot.current.lat, snapshot.current.lng);
  state.done.setAttribute("d", path([...cache.projected.slice(0, snapshot.index + 1), current]));
  state.remain.setAttribute("d", path([current, ...cache.projected.slice(snapshot.index + 1)]));
  for (const circle of state.current) { circle.setAttribute("cx", String(current.x)); circle.setAttribute("cy", String(current.y)); }
  state.checkpoints.forEach((cp, i) => cp.classList.toggle("passed", snapshot.checkpointPassed[i]));
  container.querySelector<HTMLElement>(".track-progress > span")!.style.width = `${snapshot.progress * 100}%`;
  container.querySelector(".track-percent")!.textContent = `${(snapshot.progress * 100).toFixed(0)}%`;
  container.querySelector(".track-distance")!.textContent = `${(snapshot.distanceM / 1000).toFixed(2)} km`;
  container.querySelector(".track-speed")!.textContent = `${snapshot.current.speed.toFixed(1)} m/s`;
  container.querySelector(".track-cadence")!.textContent = `${snapshot.current.cadence.toFixed(0)} SPM`;
  return snapshot;
}
