import { call, isMacOS, isTauri, windowControls } from "./api";
import type { AccountItem, MacosCaptureStatus, RunConfig, StartRunResult, WechatWindowStatus } from "./api";
import { ICON } from "./icons";
import { renderSimulationMap, type SimulationTrack } from "./track-map";

/* ============================== 类型与常量 ============================== */

type Page = "home" | "help" | "run" | "simulation";
type Modal = null | "addAccount" | "quickConfirm" | "deleteConfirm" | "stopConfirm";
type LogLevel = "INFO" | "SUCCESS" | "WARN" | "ERROR";
type RunPhase = "starting" | "checkpoints" | "waiting" | "finishing" | "between";

interface LogEntry {
  timestamp: string;
  level: LogLevel;
  message: string;
}

interface Checkpoint {
  name: string;
  lng: number;
  lat: number;
  status: "waiting" | "active" | "done";
}

interface RunResult {
  kind: "done" | "failed" | "stopped";
  title: string;
  detail: string;
  tips?: string[];
}

const CHECKPOINTS: Omit<Checkpoint, "status">[] = [
  { name: "北侧起点", lng: 121.51818147705078, lat: 30.837721567871094 },
  { name: "东侧弯道", lng: 121.52092847705076, lat: 30.834883567871294 },
  { name: "中心径道", lng: 121.51926147705322, lat: 30.835872567871354 },
  { name: "西南终点", lng: 121.51749847705033, lat: 30.835306567871091 },
];

const SUPPORT_EMAIL = "https://github.com/wwrrj/Shnu-Runner";

const LIMITS = {
  distanceKm: { min: 0.5, max: 10, step: 0.1 },
  minutes: { min: 1, max: 25, step: 1 },
  seconds: { min: 0, max: 59, step: 1 },
  count: { min: 1, max: 20, step: 1 },
} as const;
type ConfigField = keyof typeof LIMITS;

const FAQ: { q: string; a: string }[] = [
  {
    q: "第一次用，该怎么操作？",
    a: `<ol>
          <li>在「跑步」页点 <b>添加账号</b>，按弹窗里的三步做完。</li>
          <li>设置好距离、用时和次数（不懂就用默认值）。</li>
          <li>点 <b>开始跑步</b>，等它自己跑完就行。</li>
        </ol>
        <p>跑步过程中请不要关闭本软件。</p>`,
  },
  {
    q: "「一键获取」失败或 macOS 怎么获取账号 ID？",
    a: `<p><b>Windows 用户</b>请逐条检查：</p>
        <ul>
          <li>用的是 <b>Windows 电脑版微信</b>，不是网页版。</li>
          <li>已经在电脑微信里打开「体锻打卡」小程序，并且是 <b>登录状态</b>。</li>
          <li>把小程序关掉重新打开一次，回到首页后再点「一键获取」。</li>
        </ul>
        <p><b>macOS 用户</b>支持通过内置临时本地监听一键获取：首次点击「安装并信任证书」（仅用于解密 <code>cpapp.1lesson.cn</code>，其他流量原样透传），然后点「开始监听获取」，在电脑微信里打开或下拉刷新一下「体锻打卡」小程序即可自动捕获，完成后会自动恢复你原有的系统代理设置。</p>`,
  },
  {
    q: "提示「请先在小程序里手动跑一次」？",
    a: `<p>这是学校系统还没给你分配路线。打开「体锻打卡」小程序，点一次 <b>开始跑步</b>，然后马上结束，再回到本软件重新开始即可。</p>`,
  },
  {
    q: "跑完以后，在哪里看成绩？",
    a: `<p>打开「体锻打卡」小程序查看跑步记录。偶尔会有几分钟延迟，稍等一下再刷新。</p>`,
  },
  {
    q: "账号 ID 是什么？会不会泄露？",
    a: `<p>它是小程序用来认出你的一串字符，<b>不是学号，也不是密码</b>。它只保存在你自己这台电脑上，只会发送给体锻打卡的服务器。</p>`,
  },
  {
    q: "支持哪些校区？",
    a: `<p>目前只支持 <b>奉贤校区</b>。如果你在徐汇校区并且会写代码，欢迎联系作者一起适配。</p>`,
  },
];

/* ============================== 小工具 ============================== */

const esc = (s: string) =>
  s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");

const pad = (n: number, w = 2) => n.toString().padStart(w, "0");

const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

const maskId = (uid: string) => (uid.length <= 10 ? uid : `${uid.slice(0, 4)}…${uid.slice(-4)}`);

const clamp = (v: number, min: number, max: number) => Math.min(max, Math.max(min, v));

function formatDuration(totalSec: number): string {
  const m = Math.floor(totalSec / 60);
  const s = totalSec % 60;
  if (m === 0) return `${s} 秒`;
  return s === 0 ? `${m} 分钟` : `${m} 分 ${s} 秒`;
}

function formatHMS(totalSec: number): string {
  const sec = Math.max(0, Math.floor(totalSec));
  const h = Math.floor(sec / 3600);
  const m = Math.floor((sec % 3600) / 60);
  const s = sec % 60;
  return `${pad(h)}:${pad(m)}:${pad(s)}`;
}

// 4 个打卡点在 2.0km 合成轨迹中的里程占比（P1 起点 0%，P2 ~23.1%，P3 ~34.8%，P4 ~44.0%，随后进入操场绕圈）
const CHECKPOINT_PROGRESS_RATIOS = [0, 0.231, 0.348, 0.44] as const;

/* ============================== 应用 ============================== */

class App {
  private page: Page = "home";
  private modal: Modal = null;

  private accounts: AccountItem[] = [];
  private selectedName = "";
  private accountMenuOpen = false;
  private deleteTarget = "";

  private config: RunConfig = {
    minutes: 12,
    seconds: 30,
    distanceKm: 2.0,
    count: 1,
    quickMode: false,
    lastSelectedAccount: "",
  };
  private moreOptionsOpen = false;

  private net: { status: "online" | "offline" | "checking"; latency: number } = { status: "checking", latency: 0 };
  private maximized = false;

  // 添加账号弹窗
  private form = {
    name: "",
    userid: "",
    manual: false,
    scanning: false,
    scanError: "",
    wechat: null as WechatWindowStatus | null,
    checkingWechat: false,
    macosCertReady: false,
    checkingCert: false,
    installingCert: false,
    certError: "",
  };

  // 跑步中
  private running = false;
  private cancelled = false;
  private run = {
    index: 1,
    total: 1,
    totalSec: 0,
    remaining: 0,
    deadline: 0,
    recordId: "",
    roundStart: 0,
    nowtimer: 0,
    lastHeartbeatAt: 0,
    signingCheckpoint: false,
    phase: "starting" as RunPhase,
    checkpoints: [] as Checkpoint[],
    completed: 0,
    account: null as AccountItem | null,
  };
  private ticker: number | null = null;
  private wakeLock: any = null;
  private simulationTrack: SimulationTrack | null = null;
  private simulationStartedAt = 0;
  private simulationElapsedMs = 0;
  private simulationLastFrame = 0;
  private simulationSpeed = 1;
  private simulationPaused = false;
  private simulationFrame: number | null = null;
  private result: RunResult | null = null;

  // 帮助
  private logs: LogEntry[] = [];
  private faqOpen = new Set<number>([0]);

  constructor() {
    if (isMacOS()) {
      document.documentElement.classList.add("platform-macos");
    }
    this.resetCheckpoints();
    this.bindGlobalEvents();
    this.init();
  }

  private async init() {
    this.log("INFO", "软件已启动");
    await this.loadState();
    void this.ensureSimulationTrack();
    this.render();
    this.checkNetwork();
    setInterval(() => this.checkNetwork(true), 25000);

    this.maximized = await windowControls.isMaximized();
    windowControls.onResized(async () => {
      const m = await windowControls.isMaximized();
      if (m !== this.maximized) {
        this.maximized = m;
        this.renderTitlebar();
      }
    });
    this.render();
  }

  /* ---------------------------- 数据 ---------------------------- */

  private get selected(): AccountItem | undefined {
    return this.accounts.find((a) => a.name === this.selectedName);
  }

  private log(level: LogLevel, message: string) {
    const d = new Date();
    const timestamp = `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
    this.logs.push({ timestamp, level, message });
    if (isTauri()) call("append_log", { timestamp, level, message }).catch(() => {});
    if (this.page === "help") this.renderLogList();
  }

  private async loadState() {
    try {
      const data = await call<{ accounts: AccountItem[]; config?: RunConfig }>("load_app_state");
      this.accounts = data.accounts || [];
      if (data.config) this.config = { ...this.config, ...data.config };
    } catch {
      try {
        this.accounts = JSON.parse(localStorage.getItem("shnu_accounts") || "[]");
        const cfg = localStorage.getItem("shnu_config");
        if (cfg) this.config = { ...this.config, ...JSON.parse(cfg) };
      } catch {
        /* 用默认值 */
      }
    }
    const last = this.config.lastSelectedAccount;
    this.selectedName = this.accounts.some((a) => a.name === last) ? last : this.accounts[0]?.name ?? "";
    this.log("INFO", `已读取本地数据：${this.accounts.length} 个账号`);
  }

  private async saveState() {
    this.config.lastSelectedAccount = this.selectedName;
    try {
      await call("save_app_state", { state: { accounts: this.accounts, config: this.config } });
    } catch (e) {
      if (isTauri()) this.log("ERROR", `保存设置失败：${e}`);
    }
    try {
      localStorage.setItem("shnu_accounts", JSON.stringify(this.accounts));
      localStorage.setItem("shnu_config", JSON.stringify(this.config));
    } catch {
      /* 忽略 */
    }
  }

  private async checkNetwork(silent = false) {
    if (!silent) {
      this.net.status = "checking";
      this.renderTitlebar();
    }
    const prev = this.net.status;
    try {
      const res = await call<{ online: boolean; latency_ms: number }>("check_network");
      this.net = { status: res.online ? "online" : "offline", latency: res.latency_ms };
    } catch {
      this.net = { status: navigator.onLine ? "online" : "offline", latency: 0 };
    }
    if (!silent || prev !== this.net.status) {
      this.log(
        this.net.status === "online" ? "SUCCESS" : "WARN",
        this.net.status === "online" ? `服务器连接正常（${this.net.latency} ms）` : "连不上体锻打卡服务器"
      );
    }
    if (this.page === "run" || this.page === "simulation") this.renderTitlebar();
    else this.render();
  }

  /* ---------------------------- 账号 ---------------------------- */

  private openAddAccount() {
    const mac = isMacOS();
    this.form = {
      name: "",
      userid: "",
      manual: false,
      scanning: false,
      scanError: "",
      wechat: null,
      checkingWechat: false,
      macosCertReady: false,
      checkingCert: mac,
      installingCert: false,
      certError: "",
    };
    this.accountMenuOpen = false;
    this.modal = "addAccount";
    this.render();
    if (mac) {
      void this.checkMacosCert();
    } else {
      void this.checkWechat();
    }
  }

  private closeModal() {
    if (this.modal === "addAccount" && isMacOS() && this.form.scanning) {
      this.cancelMacosCapture();
    }
    this.modal = null;
    this.renderModal();
  }

  private async checkMacosCert() {
    this.form.checkingCert = true;
    this.form.certError = "";
    this.renderModal();
    try {
      const st = await call<MacosCaptureStatus>("check_macos_capture_status");
      this.form.macosCertReady = st.cert_installed;
    } catch (e) {
      this.form.macosCertReady = false;
      this.form.certError = String(e);
    }
    this.form.checkingCert = false;
    if (this.modal === "addAccount") this.renderModal();
  }

  private async installMacosCert() {
    if (this.form.installingCert) return;
    this.form.installingCert = true;
    this.form.certError = "";
    this.renderModal();
    this.log("INFO", "正在安装并信任 macOS 本地监听证书");
    try {
      const msg = await call<string>("install_macos_capture_cert");
      this.log("SUCCESS", msg);
      await this.checkMacosCert();
      if (this.form.macosCertReady) {
        this.toast("本地证书已就绪，可以开始监听获取", "ok");
      }
    } catch (e) {
      this.form.certError = String(e);
      this.log("ERROR", `安装本地证书失败：${e}`);
    }
    this.form.installingCert = false;
    if (this.modal === "addAccount") this.renderModal();
  }

  private cancelMacosCapture() {
    this.form.scanning = false;
    void call("cancel_macos_wechat_capture").catch(() => {});
    this.log("INFO", "已取消 macOS 本地监听并恢复系统代理");
    if (this.modal === "addAccount") this.renderModal();
  }

  private async checkWechat() {
    this.form.checkingWechat = true;
    this.renderModal();
    try {
      this.form.wechat = await call<WechatWindowStatus>("check_wechat_window");
      if (this.form.wechat?.supported === false) {
        this.form.manual = true;
      }
    } catch {
      this.form.wechat = { supported: !isMacOS(), online: false, pid: 0, message: "" };
    }
    this.form.checkingWechat = false;
    this.renderModal();
  }

  private async scanUserId() {
    if (this.form.scanning) return;
    const mac = isMacOS();
    this.form.scanning = true;
    this.form.scanError = "";
    this.renderModal();
    this.log("INFO", mac ? "已开启 macOS 临时本地监听，等待「体锻打卡」请求…" : "开始从微信小程序读取账号 ID");
    try {
      const cmd = mac ? "start_macos_wechat_capture" : "scan_wechat_user_id";
      const uid = (await call<string>(cmd))?.trim();
      if (uid) {
        this.form.userid = uid;
        this.log("SUCCESS", `已读取账号 ID：${maskId(uid)}`);
        if (mac) this.toast("已捕获账号 ID，并已自动恢复系统代理", "ok");
      } else {
        this.form.scanError = "没读到账号，确认小程序已经登录，再试一次";
        this.log("WARN", "没有读到账号 ID");
      }
    } catch (e) {
      const msg = String(e || "");
      if (mac && msg.includes("已取消")) {
        this.form.scanError = "";
      } else {
        this.form.scanError = mac
          ? msg || "监听失败，请确认证书已信任并在微信内刷新「体锻打卡」小程序"
          : "没读到账号，确认小程序已经打开并登录，再试一次";
        this.log("ERROR", `读取账号 ID 失败：${e}`);
      }
    }
    this.form.scanning = false;
    if (this.modal !== "addAccount") return;
    if (mac) {
      this.renderModal();
      if (this.form.userid.trim()) document.getElementById("f-name")?.focus();
    } else {
      await this.checkWechat();
    }
  }

  private async saveAccount() {
    const name = this.form.name.trim();
    const userid = this.form.userid.trim();
    if (!userid) return this.toast("还没有账号 ID，先点「一键获取」", "warn");
    if (!name) return this.toast("给账号起个名字吧", "warn");
    if (this.accounts.some((a) => a.name === name)) return this.toast("这个名字已经用过了，换一个吧", "warn");
    if (this.accounts.some((a) => a.userid === userid)) return this.toast("这个账号已经添加过了", "warn");

    this.accounts.push({ name, userid });
    this.selectedName = name;
    this.modal = null;
    await this.saveState();
    this.log("SUCCESS", `添加了账号「${name}」`);
    this.toast(`已添加「${name}」`, "ok");
    this.render();
  }

  private async deleteAccount() {
    const target = this.deleteTarget;
    this.accounts = this.accounts.filter((a) => a.name !== target);
    if (this.selectedName === target) this.selectedName = this.accounts[0]?.name ?? "";
    this.modal = null;
    await this.saveState();
    this.log("WARN", `删除了账号「${target}」`);
    this.toast(`已删除「${target}」`);
    this.render();
  }

  /* ---------------------------- 设置 ---------------------------- */

  private setField(field: ConfigField, value: number) {
    const { min, max } = LIMITS[field];
    if (!Number.isFinite(value)) value = this.config[field];
    if (field === "distanceKm") this.config.distanceKm = clamp(Math.round(value * 10) / 10, min, max);
    else this.config[field] = clamp(Math.round(value), min, max);
    this.saveState();
  }

  private get roundSec() {
    return this.config.minutes * 60 + this.config.seconds;
  }

  private paceText(): string {
    const secPerKm = Math.round(this.roundSec / Math.max(this.config.distanceKm, 0.1));
    return `${Math.floor(secPerKm / 60)}′${pad(secPerKm % 60)}″`;
  }

  private totalText(): string {
    if (this.config.quickMode) return "几秒钟";
    const total = this.config.count * (this.roundSec + 4);
    return `约 ${Math.ceil(total / 60)} 分钟`;
  }

  /* ---------------------------- 跑步流程 ---------------------------- */

  private resetCheckpoints() {
    this.run.checkpoints = CHECKPOINTS.map((c) => ({ ...c, status: "waiting" }));
  }

  private async ensureSimulationTrack(): Promise<SimulationTrack | null> {
    if (this.simulationTrack) return this.simulationTrack;
    try {
      const track = await call<SimulationTrack>("get_simulation_track");
      if (track?.synthetic && track.nodes?.length && track.checkpoints?.length === 4) {
        this.simulationTrack = track;
        return track;
      }
    } catch {
      /* 本地路线加载失败时不阻塞主流程 */
    }
    return null;
  }

  private updateLiveRunMap() {
    if (this.page !== "run" || !this.simulationTrack || this.result) return;
    const map = document.getElementById("simulation-map");
    if (!map) return;
    const r = this.run;
    let progress = 0;
    if (r.phase === "finishing" || r.phase === "between") {
      progress = 1;
    } else if (r.phase === "waiting" && r.totalSec > 0) {
      const leftMs = r.deadline > 0 ? Math.max(0, r.deadline - Date.now()) : r.remaining * 1000;
      progress = clamp(1 - leftMs / (r.totalSec * 1000), 0, 1);
    }
    const trackElapsedMs = progress * this.simulationTrack.totalDurationS * 1000;
    renderSimulationMap(map, this.simulationTrack, trackElapsedMs);
  }

  private async startRun() {
    const account = this.selected;
    if (!account) return this.toast("先添加一个账号", "warn");
    if (this.net.status === "offline") return this.toast("网络没连上，连好网再试", "warn");

    await this.saveState();
    await this.ensureSimulationTrack();
    this.running = true;
    this.cancelled = false;
    this.result = null;
    this.run = {
      ...this.run,
      index: 1,
      total: this.config.count,
      totalSec: this.roundSec,
      remaining: this.roundSec,
      recordId: "",
      phase: "starting",
      completed: 0,
      account,
    };
    this.resetCheckpoints();
    this.page = "run";
    this.accountMenuOpen = false;
    this.render();
    this.acquireWakeLock();

    this.log(
      "INFO",
      `开始跑步：「${account.name}」，每次 ${this.config.distanceKm} 公里 / ${formatDuration(this.roundSec)}，共 ${this.config.count} 次${this.config.quickMode ? "（跳过等待）" : ""}`
    );
    this.runRound(account);
  }

  private async startSimulation() {
    if (this.running) return;
    try {
      const track = await call<SimulationTrack>("get_simulation_track");
      if (!track.synthetic) throw new Error("轨迹缺少 synthetic 安全标识");
      if (!track.nodes?.length || !track.checkpoints || track.checkpoints.length !== 4) {
        throw new Error("模拟路线数据不完整");
      }
      this.simulationTrack = track;
      this.simulationElapsedMs = 0;
      this.simulationSpeed = 1;
      this.simulationPaused = false;
      this.simulationLastFrame = 0;
      this.running = true;
      this.cancelled = false;
      this.result = null;
      this.run = {
        ...this.run,
        index: 1,
        total: 1,
        totalSec: Math.round(track.totalDurationS),
        remaining: Math.round(track.totalDurationS),
        recordId: "SIMULATION",
        roundStart: Date.now(),
        deadline: Date.now() + track.totalDurationS * 1000,
        phase: "waiting",
        completed: 0,
        account: null,
        checkpoints: track.checkpoints.map((cp) => ({
          name: cp.name,
          lat: cp.lat,
          lng: cp.lng,
          status: "waiting" as const,
        })),
      };
      this.page = "simulation";
      this.render();
      this.log("INFO", "已启动本地合成路线模拟；不会调用建单、打卡或结算接口");
      this.startSimulationClock();
      this.acquireWakeLock();
    } catch (error) {
      this.toast(`无法载入本地模拟路线：${error}`, "warn");
    }
  }

  private startSimulationClock() {
    if (this.simulationFrame !== null) cancelAnimationFrame(this.simulationFrame);
    const tick = (now: number) => {
      if (!this.running || this.cancelled || !this.simulationTrack) return;
      if (!this.simulationPaused && this.simulationLastFrame > 0) {
        this.simulationElapsedMs += (now - this.simulationLastFrame) * this.simulationSpeed;
      }
      this.simulationLastFrame = now;
      const elapsedMs = Math.min(this.simulationTrack.totalDurationS * 1000, this.simulationElapsedMs);
      this.run.remaining = Math.max(0, Math.ceil((this.simulationTrack.totalDurationS * 1000 - elapsedMs) / 1000));
      this.updateSimulationFrame(elapsedMs);
      if (elapsedMs >= this.simulationTrack.totalDurationS * 1000) {
        this.stopSimulation();
        return;
      }
      this.simulationFrame = requestAnimationFrame(tick);
    };
    this.simulationFrame = requestAnimationFrame(tick);
  }

  private updateSimulationFrame(elapsedMs: number) {
    if (this.page !== "simulation" || !this.simulationTrack) return;
    const track = this.simulationTrack;
    const origin = track.nodes[0].timestamp;
    for (let i = 0; i < this.run.checkpoints.length; i++) {
      const checkpoint = this.run.checkpoints[i];
      checkpoint.status = elapsedMs + origin >= track.checkpoints[i].timestamp ? "done" : "waiting";
    }
    const map = document.getElementById("simulation-map");
    if (map) renderSimulationMap(map, track, elapsedMs);
    const time = document.getElementById("ring-time");
    const arc = document.getElementById("ring-arc");
    if (time) time.textContent = this.clockText();
    if (arc) arc.setAttribute("stroke-dashoffset", this.ringOffset().toFixed(2));
    const controls = document.getElementById("simulation-controls");
    if (controls && document.activeElement?.closest("#simulation-controls") !== controls) {
      controls.innerHTML = this.simulationControlsHTML();
    }
  }

  private simulationControlsHTML() {
    return `<div class="simulation-controls">
      <div class="simulation-control-heading"><span>本地回放速度</span><strong>${this.simulationSpeed}×</strong></div>
      <input aria-label="本地回放速度" class="simulation-speed" data-action="simulation-speed" type="range" min="1" max="20" step="1" value="${this.simulationSpeed}">
      <div class="simulation-speed-ticks"><span>1×</span><span>10×</span><span>20×</span></div>
      <div class="simulation-actions">
        <button class="btn btn-secondary" data-action="simulation-pause">${this.simulationPaused ? `${ICON.play}继续` : `${ICON.pause}暂停`}</button>
        <button class="btn btn-outline-danger" data-action="simulation-stop">停止</button>
      </div>
    </div>`;
  }

  private pauseSimulation() {
    if (!this.running) return;
    this.simulationPaused = !this.simulationPaused;
    this.simulationLastFrame = 0;
    this.renderRun();
    this.startSimulationClock();
  }

  private stopSimulation() {
    if (this.simulationFrame !== null) cancelAnimationFrame(this.simulationFrame);
    this.simulationFrame = null;
    this.running = false;
    this.cancelled = false;
    this.releaseWakeLock();
    this.run.phase = "finishing";
    const finished = this.simulationElapsedMs >= (this.simulationTrack?.totalDurationS ?? 0) * 1000;
    this.result = {
      kind: finished ? "done" : "stopped",
      title: finished ? "本地路线模拟完成" : "本地路线模拟已停止",
      detail: `已回放 ${(this.simulationElapsedMs / 1000).toFixed(0)} 秒。合成轨迹仅用于界面和算法测试，不是实测记录，也未提交。`,
    };
    this.page = "run";
    this.log("INFO", finished ? "本地合成路线回放结束（未提交数据）" : "本地合成路线回放已停止（未提交数据）");
    this.render();
  }

  private async signInCheckpointAt(account: AccountItem, index: number): Promise<void> {
    const r = this.run;
    const cp = r.checkpoints[index];
    if (!cp || cp.status === "done" || cp.status === "active" || this.cancelled) return;
    cp.status = "active";
    this.renderRun();
    try {
      const ok = await call<boolean>("api_sign_in_checkpoint", {
        userId: account.userid,
        recordId: r.recordId,
        lng: cp.lng,
        lat: cp.lat,
      });
      if (this.cancelled) return;
      cp.status = "done";
      this.renderRun();
      this.log(ok ? "SUCCESS" : "WARN", `${cp.name}${ok ? " 打卡成功" : " 已提交，服务器未确认"}`);
    } catch (e) {
      if (this.cancelled) return;
      cp.status = "done";
      this.renderRun();
      this.log("WARN", `${cp.name} 打卡请求异常：${e}`);
    }
  }

  private async sendHeartbeat(account: AccountItem, elapsedSec: number): Promise<void> {
    const r = this.run;
    if (!r.recordId || this.cancelled) return;
    const progress = r.totalSec > 0 ? Math.min(1, Math.max(0, elapsedSec / r.totalSec)) : 0;
    const currentMileage = Number((this.config.distanceKm * progress).toFixed(2));
    const nowtime = Math.floor(Date.now() / 1000) * 1000;
    const nowtimer = r.nowtimer || r.roundStart + 1500000;
    const timeLeft = Math.max(0, Math.floor((nowtimer - nowtime) / 1000));
    try {
      await call<boolean>("api_save_running_data", {
        userId: account.userid,
        recordId: r.recordId,
        mileage: currentMileage,
        totalTime: formatHMS(elapsedSec),
        timeLeft,
        nowtime,
        nowtimer,
      });
    } catch {
      /* 心跳失败不中断本地计时 */
    }
  }

  private async runRound(account: AccountItem): Promise<void> {
    if (this.cancelled) return;
    const r = this.run;
    this.resetCheckpoints();
    r.remaining = r.totalSec;
    r.recordId = "";
    r.signingCheckpoint = false;
    r.phase = "starting";
    this.renderRun();
    this.log("INFO", `第 ${r.index}/${r.total} 次：正在创建跑步记录`);

    try {
      const res = await call<StartRunResult>("api_start_running_with_retry", { userId: account.userid });
      if (this.cancelled) return;

      if (res.retried_random_route) this.log("WARN", "服务器要求重新选路线，已自动选好");

      if (!res.success || !res.record_id) {
        this.log("ERROR", `创建跑步记录失败：${res.error_message}`);
        const needManual = res.error_message.includes("手动");
        return this.finishWith({
          kind: "failed",
          title: "没能开始跑步",
          detail: needManual ? "学校系统还没给你分配路线。" : res.error_message || "服务器没有回应。",
          tips: needManual
            ? ["打开「体锻打卡」小程序，点一次开始跑步，然后马上结束", "回到这里，重新点「开始跑步」"]
            : ["检查网络是否正常", "确认账号 ID 是最新的：删掉账号后重新添加一次", "仍然不行，到「帮助」页导出运行记录，发给作者"],
        });
      }

      if (res.checkpoints && res.checkpoints.length === 4) {
        r.checkpoints = res.checkpoints.map((c) => ({
          name: c.name,
          lat: c.lat,
          lng: c.lng,
          status: "waiting" as const,
        }));
      }

      // 对齐小程序 Date.parse(new Date()) 整秒毫秒时间戳与 +25 分钟（1500000ms）截止时间
      const nowSecMs = Math.floor(Date.now() / 1000) * 1000;
      r.recordId = res.record_id;
      r.roundStart = nowSecMs;
      r.nowtimer = nowSecMs + 1500000;
      r.lastHeartbeatAt = Date.now();
      this.log("SUCCESS", `第 ${r.index}/${r.total} 次：跑步记录已创建（编号 ${r.recordId}）`);

      if (this.config.quickMode) {
        r.phase = "checkpoints";
        for (let i = 0; i < r.checkpoints.length; i++) {
          if (this.cancelled) return;
          await this.signInCheckpointAt(account, i);
          await sleep(180);
        }
        if (this.cancelled) return;
        r.remaining = 0;
        r.phase = "finishing";
        this.renderRun();
        await sleep(250);
        await this.submitRound(account);
        return this.nextRound(account);
      }

      // 正常模式：先在起点（P1，0%）完成第 1 个打卡点签到，随后边计时边按轨迹进度依次打卡 P2/P3/P4 并每 5s 发送心跳
      r.phase = "checkpoints";
      await this.signInCheckpointAt(account, 0);
      if (this.cancelled) return;
      this.log("INFO", "起点已打卡，开始计时并沿路线依次打卡");
      this.startCountdown(account);
    } catch (e) {
      this.log("ERROR", `跑步出错：${e}`);
      this.finishWith({
        kind: "failed",
        title: "跑步中断了",
        detail: "和服务器的连接出了问题。",
        tips: ["检查网络后重新开始", "已经完成的次数不受影响"],
      });
    }
  }

  private startCountdown(account: AccountItem) {
    const r = this.run;
    r.phase = "waiting";
    r.deadline = Date.now() + r.totalSec * 1000;
    r.lastHeartbeatAt = Date.now();
    this.stopTicker();
    // 按真实时间算剩余秒数，窗口最小化时计时器变慢也不会算错
    this.ticker = window.setInterval(async () => {
      if (this.cancelled) return this.stopTicker();
      const now = Date.now();
      const left = Math.max(0, Math.ceil((r.deadline - now) / 1000));
      const elapsedSec = Math.max(0, r.totalSec - left);
      if (left !== r.remaining) {
        r.remaining = left;
        this.renderRunTick();
      } else {
        this.updateLiveRunMap();
      }

      // 每 5 秒上报一次 saveRunningData 心跳（对齐小程序 setInterval(getMaker, 5000)）
      if (now - r.lastHeartbeatAt >= 5000 && left > 0) {
        r.lastHeartbeatAt = now;
        void this.sendHeartbeat(account, elapsedSec);
      }

      // 按轨迹进度依次触发 P2（~23.1%）、P3（~34.8%）、P4（~44.0%）打卡
      if (!r.signingCheckpoint) {
        for (let i = 1; i < r.checkpoints.length; i++) {
          if (r.checkpoints[i].status === "waiting") {
            const triggerSec = Math.round(r.totalSec * (CHECKPOINT_PROGRESS_RATIOS[i] ?? 0.44));
            if (elapsedSec >= triggerSec) {
              r.signingCheckpoint = true;
              void this.signInCheckpointAt(account, i).finally(() => {
                r.signingCheckpoint = false;
              });
            }
            break;
          }
        }
      }

      if (left === 0) {
        this.stopTicker();
        // 确保全部 4 个打卡点均已打卡后再结算
        for (let i = 0; i < r.checkpoints.length; i++) {
          if (this.cancelled) return;
          if (r.checkpoints[i].status !== "done") {
            await this.signInCheckpointAt(account, i);
          }
        }
        if (this.cancelled) return;
        r.phase = "finishing";
        this.renderRun();
        this.log("INFO", `第 ${r.index}/${r.total} 次：时间到，正在提交成绩`);
        await this.submitRound(account);
        this.nextRound(account);
      }
    }, 250);
  }

  private stopTicker() {
    if (this.ticker !== null) {
      clearInterval(this.ticker);
      this.ticker = null;
    }
  }

  private async submitRound(account: AccountItem) {
    const r = this.run;
    if (!r.recordId) return;
    const elapsedSec = this.config.quickMode
      ? r.totalSec
      : Math.max(r.totalSec, Math.round((Date.now() - r.roundStart) / 1000));
    const timeLeftSec = Math.max(0, 1500 - elapsedSec);
    const totalTimeMin = Math.min(25, Math.max(1, 25 - Math.floor(timeLeftSec / 60)));
    try {
      const ok = await call<boolean>("api_finish_running", {
        userId: account.userid,
        recordId: r.recordId,
        mileage: this.config.distanceKm,
        elapsedSec,
      });
      r.completed++;
      this.log(
        ok ? "SUCCESS" : "WARN",
        `第 ${r.index}/${r.total} 次：成绩${ok ? "已提交" : "提交后服务器未确认"}（${this.config.distanceKm.toFixed(2)} 公里，结算时长 ${totalTimeMin} 分钟）`
      );
    } catch (e) {
      this.log("ERROR", `提交成绩出错：${e}`);
    }
  }

  private async nextRound(account: AccountItem): Promise<void> {
    if (this.cancelled) return;
    const r = this.run;
    if (r.index < r.total) {
      r.phase = "between";
      this.renderRun();
      await sleep(750);
      if (this.cancelled) return;
      r.index++;
      return this.runRound(account);
    }
    this.log("SUCCESS", `全部完成，共 ${r.total} 次`);
    this.finishWith({
      kind: "done",
      title: "跑完啦",
      detail: `已为「${account.name}」完成 ${r.total} 次跑步。成绩可以在「体锻打卡」小程序里查看。`,
    });
  }

  private async stopRun() {
    if (!this.running) return;
    this.cancelled = true;
    this.stopTicker();
    this.modal = null;
    this.run.phase = "finishing";
    this.renderRun();
    this.log("WARN", "手动停止跑步（未向服务器提交结算，本次记录不计入成绩）");
    const done = this.run.completed;
    this.finishWith({
      kind: "stopped",
      title: "已停止",
      detail: done > 0 ? `已完成的 ${done} 次成绩有效，剩下的没有跑。` : "这一次没有计入成绩。",
    });
  }

  private finishWith(result: RunResult) {
    this.stopTicker();
    this.running = false;
    this.result = result;
    this.releaseWakeLock();
    if (this.modal === "stopConfirm") this.modal = null;
    this.render();
  }

  private async acquireWakeLock() {
    try {
      this.wakeLock = await (navigator as any).wakeLock?.request("screen");
    } catch {
      this.wakeLock = null;
    }
  }

  private releaseWakeLock() {
    try {
      this.wakeLock?.release();
    } catch {
      /* 忽略 */
    }
    this.wakeLock = null;
  }

  /* ---------------------------- 帮助页操作 ---------------------------- */

  private async exportLogs() {
    if (isTauri()) {
      try {
        const path = await call<string>("export_logs_to_file");
        this.log("SUCCESS", `运行记录已导出：${path}`);
        this.toast(`已保存到 ${path}`, "ok");
      } catch (e) {
        this.toast(`导出失败：${e}`, "warn");
      }
      return;
    }
    const content = this.logs.map((l) => `[${l.timestamp}] [${l.level}] ${l.message}`).join("\n");
    const url = URL.createObjectURL(new Blob([content], { type: "text/plain;charset=utf-8" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = `shnurunning_logs_${Date.now()}.txt`;
    a.click();
    URL.revokeObjectURL(url);
    this.toast("已导出", "ok");
  }

  private async clearLogs() {
    this.logs = [];
    if (isTauri()) call("clear_logs").catch(() => {});
    this.renderLogList();
    this.toast("运行记录已清空");
  }

  private async copy(text: string, msg: string) {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      const ta = document.createElement("textarea");
      ta.value = text;
      document.body.appendChild(ta);
      ta.select();
      document.execCommand("copy");
      ta.remove();
    }
    this.toast(msg, "ok");
  }

  private toast(text: string, tone: "ok" | "warn" | "plain" = "plain") {
    let stack = document.getElementById("toasts");
    if (!stack) {
      stack = document.createElement("div");
      stack.id = "toasts";
      stack.className = "toasts";
      document.body.appendChild(stack);
    }
    const el = document.createElement("div");
    el.className = `toast ${tone}`;
    const icon = tone === "ok" ? ICON.check : tone === "warn" ? ICON.info : "";
    el.innerHTML = `${icon ? `<span class="toast-icon">${icon}</span>` : ""}<span>${esc(text)}</span>`;
    stack.appendChild(el);
    setTimeout(() => el.classList.add("leaving"), 2600);
    setTimeout(() => el.remove(), 2900);
  }

  /* ============================== 渲染 ============================== */

  private render() {
    const root = document.getElementById("app");
    if (!root) return;
    const scroll = document.getElementById("content")?.scrollTop ?? 0;
    root.innerHTML = `
      <header id="titlebar" class="titlebar" data-tauri-drag-region>${this.titlebarHTML()}</header>
      <main id="content" class="content page-${this.page}">${this.pageHTML()}</main>
      <div id="modal-root">${this.modalHTML()}</div>
    `;
    const content = document.getElementById("content");
    if (content) content.scrollTop = scroll;
    if (this.page === "help") this.scrollLogsToBottom();
    if (!this.result) {
      if (this.page === "simulation" && this.simulationTrack) {
        this.updateSimulationFrame(this.simulationElapsedMs);
      } else if (this.page === "run") {
        this.updateLiveRunMap();
      }
    }
  }

  private renderTitlebar() {
    const el = document.getElementById("titlebar");
    if (el) el.innerHTML = this.titlebarHTML();
  }

  private renderModal() {
    const el = document.getElementById("modal-root");
    if (!el) return;
    // 保留输入框焦点和光标位置
    const active = document.activeElement as HTMLInputElement | null;
    const focusId = active?.id;
    const caret = active?.selectionStart ?? null;
    el.innerHTML = this.modalHTML();
    if (focusId) {
      const next = document.getElementById(focusId) as HTMLInputElement | null;
      if (next) {
        next.focus();
        if (caret !== null) next.setSelectionRange(caret, caret);
      }
    }
  }

  private renderRun() {
    if (this.page !== "run" && this.page !== "simulation") return;
    const el = document.getElementById("content");
    if (el) el.innerHTML = this.pageHTML();
    if (this.page === "simulation" && this.simulationTrack) {
      this.updateSimulationFrame(this.simulationElapsedMs);
    } else if (this.page === "run") {
      this.updateLiveRunMap();
    }
  }

  private renderRunTick() {
    const time = document.getElementById("ring-time");
    const arc = document.getElementById("ring-arc");
    if (!time || !arc) return this.renderRun();
    time.textContent = this.clockText();
    arc.setAttribute("stroke-dashoffset", this.ringOffset().toFixed(2));
    this.updateLiveRunMap();
  }

  private renderLogList() {
    const el = document.getElementById("log-list");
    if (!el) return;
    el.innerHTML = this.logListHTML();
    const count = document.getElementById("log-count");
    if (count) count.textContent = `${this.logs.length} 条`;
    this.scrollLogsToBottom();
  }

  private scrollLogsToBottom() {
    requestAnimationFrame(() => {
      const el = document.getElementById("log-list");
      if (el) el.scrollTop = el.scrollHeight;
    });
  }

  /* ---------------------------- 标题栏 ---------------------------- */

  private titlebarHTML(): string {
    const tabs = this.running
      ? `<div class="tb-running" data-tauri-drag-region><span class="pulse-dot"></span>跑步中</div>`
      : `<nav class="tabs" role="tablist">
           <button class="tab ${this.page !== "help" ? "on" : ""}" data-action="nav" data-page="home" role="tab">跑步</button>
           <button class="tab ${this.page === "help" ? "on" : ""}" data-action="nav" data-page="help" role="tab">帮助</button>
         </nav>`;

    const netLabel =
      this.net.status === "online" ? "已联网" : this.net.status === "checking" ? "检测中" : "未联网";
    const netTitle =
      this.net.status === "online" ? `服务器连接正常，延迟 ${this.net.latency} ms。点击重新检测` : "点击重新检测网络";

    return `
      <div class="tb-brand" data-tauri-drag-region>
        <span class="tb-logo" data-tauri-drag-region>${ICON.logo}</span>
        <span class="tb-name" data-tauri-drag-region>SHNU 跑步助手</span>
      </div>
      ${tabs}
      <div class="tb-right" data-tauri-drag-region>
        <button class="net net-${this.net.status}" data-action="recheck-net" title="${netTitle}">
          <span class="net-dot"></span>${netLabel}
        </button>
        ${
          isMacOS()
            ? ""
            : `<div class="win-ctrls">
                 <button class="win-btn" data-action="win-min" title="最小化" aria-label="最小化">${ICON.winMin}</button>
                 <button class="win-btn" data-action="win-max" title="${this.maximized ? "还原" : "最大化"}" aria-label="最大化">${this.maximized ? ICON.winRestore : ICON.winMax}</button>
                 <button class="win-btn close" data-action="win-close" title="关闭" aria-label="关闭">${ICON.winClose}</button>
               </div>`
        }
      </div>
    `;
  }

  private pageHTML(): string {
    if (this.page === "help") return this.helpHTML();
    if (this.page === "run" || this.page === "simulation") return this.result ? this.resultHTML() : this.runHTML();
    return this.homeHTML();
  }

  /* ---------------------------- 首页 ---------------------------- */

  private homeHTML(): string {
    const acc = this.selected;
    const offline = this.net.status === "offline";
    return `
      <div class="column">
        ${
          offline
            ? `<div class="banner warn">
                 <span class="banner-icon">${ICON.wifiOff}</span>
                 <span class="banner-text">连不上学校服务器，请检查网络。</span>
                 <button class="btn btn-sm btn-ghost" data-action="recheck-net">${ICON.refresh}重试</button>
               </div>`
            : ""
        }

        <section class="card">
          <h2 class="card-title">账号</h2>
          ${acc ? this.accountPickerHTML(acc) : this.accountEmptyHTML()}
        </section>

        <section class="card">
          <h2 class="card-title">跑步设置</h2>
          <div class="rows">
            <div class="row">
              <div class="row-label">距离</div>
              ${this.stepperHTML("distanceKm", this.config.distanceKm.toFixed(1), "公里")}
            </div>
            <div class="row">
              <div class="row-label">用时</div>
              <div class="row-controls">
                ${this.stepperHTML("minutes", String(this.config.minutes), "分")}
                ${this.stepperHTML("seconds", String(this.config.seconds), "秒")}
              </div>
            </div>
            <div class="row">
              <div class="row-label">次数</div>
              ${this.stepperHTML("count", String(this.config.count), "次")}
            </div>
          </div>

          <div class="summary">
            <div class="summary-item">
              <span class="summary-k">平均配速</span>
              <span class="summary-v num">${this.paceText()}<small> / 公里</small></span>
            </div>
            <div class="summary-item">
              <span class="summary-k">全部跑完</span>
              <span class="summary-v">${this.totalText()}</span>
            </div>
          </div>

          <button class="more-toggle ${this.moreOptionsOpen ? "open" : ""}" data-action="toggle-more" aria-expanded="${this.moreOptionsOpen}">
            <span class="more-chevron">${ICON.chevronRight}</span>更多选项
            ${this.config.quickMode && !this.moreOptionsOpen ? `<span class="chip warn">已开启跳过等待</span>` : ""}
          </button>
          ${
            this.moreOptionsOpen
              ? `<div class="more-body">
                   <label class="switch-row">
                     <div>
                       <div class="switch-title">跳过等待，立即完成</div>
                       <div class="switch-sub">不推荐。记录的用时会很不正常，容易被发现。</div>
                     </div>
                     <span class="switch">
                       <input type="checkbox" data-action="toggle-quick" ${this.config.quickMode ? "checked" : ""} />
                       <span class="switch-track"></span>
                     </span>
                   </label>
                 </div>`
              : ""
          }
        </section>

        <div class="cta">
          <button class="btn btn-primary btn-xl" data-action="start" ${acc ? "" : "disabled"}>
            ${ICON.play}<span>开始跑步</span>
          </button>
          <p class="cta-hint">${acc ? "开始后请保持本软件开着，跑完会提示你" : "先添加账号，才能开始跑步"}</p>
          <button class="btn btn-secondary" data-action="start-simulation">${ICON.play}<span>路线模拟</span></button>
          <p class="cta-hint">本地回放地图与轨迹，不创建记录、不打卡、不提交</p>
        </div>
      </div>
    `;
  }

  private accountEmptyHTML(): string {
    return `
      <div class="acc-empty">
        <div class="acc-empty-icon">${ICON.user}</div>
        <div class="acc-empty-text">
          <div class="acc-empty-title">还没有添加账号</div>
          <div class="acc-empty-sub">只需添加一次，以后打开就能直接用</div>
        </div>
        <button class="btn btn-primary" data-action="add-account">${ICON.plus}添加账号</button>
      </div>
    `;
  }

  private accountPickerHTML(acc: AccountItem): string {
    const initial = esc([...acc.name][0] ?? "?");
    const items = this.accounts
      .map(
        (a, i) => `
        <div class="menu-item ${a.name === acc.name ? "on" : ""}" data-action="select-account" data-index="${i}" role="option">
          <span class="avatar sm">${esc([...a.name][0] ?? "?")}</span>
          <span class="menu-name">${esc(a.name)}</span>
          ${a.name === acc.name ? `<span class="menu-check">${ICON.check}</span>` : ""}
          <button class="icon-btn danger" data-action="ask-delete" data-index="${i}" title="删除这个账号" aria-label="删除 ${esc(a.name)}">${ICON.trash}</button>
        </div>`
      )
      .join("");

    return `
      <div class="acc-picker" id="acc-picker">
        <button class="acc-current ${this.accountMenuOpen ? "open" : ""}" data-action="toggle-account-menu" aria-haspopup="listbox" aria-expanded="${this.accountMenuOpen}">
          <span class="avatar">${initial}</span>
          <span class="acc-info">
            <span class="acc-name">${esc(acc.name)}</span>
            <span class="acc-sub">ID ${esc(maskId(acc.userid))}</span>
          </span>
          <span class="acc-switch">${this.accounts.length > 1 ? "切换" : "管理"}${ICON.chevronDown}</span>
        </button>
        ${
          this.accountMenuOpen
            ? `<div class="menu" role="listbox">
                 ${items}
                 <div class="menu-sep"></div>
                 <button class="menu-item add" data-action="add-account">
                   <span class="avatar sm ghost">${ICON.plus}</span>
                   <span class="menu-name">添加新账号</span>
                 </button>
               </div>`
            : ""
        }
      </div>
    `;
  }

  private stepperHTML(field: ConfigField, value: string, unit: string): string {
    const { min, max, step } = LIMITS[field];
    const num = Number(value);
    return `
      <div class="stepper">
        <button class="step-btn" data-action="step" data-field="${field}" data-dir="-1" ${num <= min ? "disabled" : ""} aria-label="减少">${ICON.minus}</button>
        <input class="step-input num" id="in-${field}" data-field="${field}" type="number" inputmode="decimal"
               min="${min}" max="${max}" step="${step}" value="${value}" />
        <button class="step-btn" data-action="step" data-field="${field}" data-dir="1" ${num >= max ? "disabled" : ""} aria-label="增加">${ICON.plus}</button>
        <span class="step-unit">${unit}</span>
      </div>
    `;
  }

  /* ---------------------------- 跑步中 ---------------------------- */

  private readonly RING_R = 92;

  private clockText(): string {
    const s = this.run.remaining;
    return `${pad(Math.floor(s / 60))}:${pad(s % 60)}`;
  }

  private ringOffset(): number {
    const c = 2 * Math.PI * this.RING_R;
    const r = this.run;
    // 圆环表示「还剩多少」：开始时是满的，随时间减少
    const left = r.totalSec > 0 ? r.remaining / r.totalSec : 0;
    return c * (1 - clamp(left, 0, 1));
  }

  private runHTML(): string {
    const r = this.run;
    const c = 2 * Math.PI * this.RING_R;
    const doneCps = r.checkpoints.filter((x) => x.status === "done").length;

    const isSimulation = this.page === "simulation";
    const status: Record<RunPhase, string> = {
      starting: isSimulation ? "载入本地合成路线…" : "正在连接服务器…",
      checkpoints: doneCps < 4 ? `${isSimulation ? "路线经过" : "正在打卡"}，第 ${doneCps + 1} / 4 个点` : "打卡完成，准备计时",
      waiting: isSimulation
        ? this.simulationPaused
          ? "模拟已暂停"
          : `本地轨迹回放 · ${this.simulationSpeed}×`
        : doneCps < 4
          ? `跑步计时中 · 已打卡 ${doneCps} / 4 个点`
          : "打卡完成，正在计时",
      finishing: isSimulation ? "模拟结束" : this.cancelled ? "正在停止…" : "时间到，正在提交成绩…",
      between: `第 ${r.index} 次完成，马上开始下一次`,
    };

    // 两个打卡点之间的停顿，也把下一个点显示为「进行中」
    const nextIdx = r.phase === "checkpoints" ? r.checkpoints.findIndex((x) => x.status !== "done") : -1;
    const cps = r.checkpoints
      .map(
        (cp, i) => `
        <li class="cp ${i === nextIdx ? "active" : cp.status}">
          <span class="cp-dot">${cp.status === "done" ? ICON.check : i + 1}</span>
          <span class="cp-name">${cp.name}</span>
        </li>`
      )
      .join("");

    const rounds =
      r.total > 1
        ? `<div class="rounds" aria-label="第 ${r.index} 次，共 ${r.total} 次">
             ${Array.from({ length: r.total }, (_, i) => `<span class="round ${i + 1 < r.index ? "done" : i + 1 === r.index ? "on" : ""}"></span>`).join("")}
           </div>`
        : "";

    return `
      <div class="run ${isSimulation ? "run-simulation" : ""}">
        ${isSimulation ? `<div class="simulation-banner">本地合成数据 · 不会创建跑步记录或提交数据</div>` : ""}
        <div class="run-head">
          <span class="chip">${isSimulation ? "路线模拟" : r.total > 1 ? `第 ${r.index} 次 · 共 ${r.total} 次` : "第 1 次 · 共 1 次"}</span>
          ${rounds}
        </div>

        <div class="ring">
          <svg viewBox="0 0 220 220" aria-hidden="true">
            <circle class="ring-track" cx="110" cy="110" r="${this.RING_R}" />
            <circle id="ring-arc" class="ring-arc" cx="110" cy="110" r="${this.RING_R}"
                    stroke-dasharray="${c.toFixed(2)}" stroke-dashoffset="${this.ringOffset().toFixed(2)}" />
          </svg>
          <div class="ring-center">
            <div id="ring-time" class="ring-time num">${this.clockText()}</div>
            <div class="ring-label">剩余时间</div>
          </div>
        </div>

        <div class="run-status ${r.phase}">
          ${r.phase === "waiting" && (!isSimulation || this.simulationPaused) ? "" : `<span class="spinner"></span>`}${status[r.phase]}
        </div>

        ${this.simulationTrack ? `<section class="simulation-map-panel"><div id="simulation-map"></div></section>` : ""}
        ${isSimulation ? `<div id="simulation-controls">${this.simulationControlsHTML()}</div>` : ""}
        <ol class="cps">${cps}</ol>

        <div class="run-meta">
          ${isSimulation ? "<span>本地路线</span><i></i>" : `<span>${esc(r.account?.name ?? "")}</span><i></i>`}
          <span>${isSimulation ? (this.simulationTrack!.totalDistanceM / 1000).toFixed(1) : this.config.distanceKm.toFixed(1)} 公里</span><i></i>
          <span>${formatDuration(r.totalSec)}</span>
        </div>

        <div class="run-foot">
          <p class="note">${ICON.monitor}${isSimulation ? "模拟数据仅作本地地图预览" : "跑步过程中请不要关闭本软件"}</p>
          ${isSimulation ? `<button class="btn btn-outline-danger" data-action="simulation-stop">停止模拟</button>` : `<button class="btn btn-outline-danger" data-action="ask-stop" ${this.cancelled ? "disabled" : ""}>停止跑步</button>`}
        </div>
      </div>
    `;
  }

  private resultHTML(): string {
    const res = this.result!;
    const icon = res.kind === "done" ? ICON.checkBig : res.kind === "failed" ? ICON.xBig : ICON.pause;
    return `
      <div class="result ${res.kind}">
        <div class="result-icon">${icon}</div>
        <h1 class="result-title">${esc(res.title)}</h1>
        <p class="result-detail">${esc(res.detail)}</p>
        ${
          res.tips?.length
            ? `<div class="result-tips">
                 <div class="result-tips-title">可以这样试试</div>
                 <ol>${res.tips.map((t) => `<li>${esc(t)}</li>`).join("")}</ol>
               </div>`
            : ""
        }
        <div class="result-actions">
          ${res.kind === "failed" ? `<button class="btn btn-secondary" data-action="nav" data-page="help">查看帮助</button>` : ""}
          <button class="btn btn-primary" data-action="nav" data-page="home">返回首页</button>
        </div>
      </div>
    `;
  }

  /* ---------------------------- 帮助页 ---------------------------- */

  private helpHTML(): string {
    const faq = FAQ.map(
      (f, i) => `
      <div class="faq-item ${this.faqOpen.has(i) ? "open" : ""}">
        <button class="faq-q" data-action="faq" data-index="${i}" aria-expanded="${this.faqOpen.has(i)}">
          <span>${f.q}</span><span class="faq-chevron">${ICON.chevronDown}</span>
        </button>
        ${this.faqOpen.has(i) ? `<div class="faq-a">${f.a}</div>` : ""}
      </div>`
    ).join("");

    return `
      <div class="column wide">
        <section class="card flush">
          <h2 class="card-title pad">常见问题</h2>
          <div class="faq">${faq}</div>
        </section>

        <section class="card">
          <div class="card-head">
            <div>
              <h2 class="card-title">运行记录 <span id="log-count" class="count">${this.logs.length} 条</span></h2>
              <p class="card-sub">遇到问题时，导出后发给作者，方便排查</p>
            </div>
            <div class="card-actions">
              <button class="btn btn-sm btn-ghost" data-action="clear-logs">${ICON.trash}清空</button>
              <button class="btn btn-sm btn-secondary" data-action="export-logs">${ICON.download}导出</button>
            </div>
          </div>
          <div id="log-list" class="log-list">${this.logListHTML()}</div>
        </section>

        <section class="card contact">
          <div>
            <h2 class="card-title">作者：wwrrj</h2>
            <p class="card-sub mono">${SUPPORT_EMAIL}</p>
          </div>
          <button class="btn btn-sm btn-secondary" data-action="copy-email">${ICON.copy}复制主页链接</button>
        </section>

        <p class="disclaimer">本软件仅供学习交流。使用自动打卡可能违反学校规定，请自行判断，后果由使用者自己承担。</p>
      </div>
    `;
  }

  private logListHTML(): string {
    if (this.logs.length === 0) return `<div class="log-empty">暂时没有记录</div>`;
    return this.logs
      .map(
        (l) => `
        <div class="log ${l.level.toLowerCase()}">
          <span class="log-time num">${l.timestamp}</span>
          <span class="log-dot"></span>
          <span class="log-msg">${esc(l.message)}</span>
        </div>`
      )
      .join("");
  }

  /* ---------------------------- 弹窗 ---------------------------- */

  private modalHTML(): string {
    switch (this.modal) {
      case "addAccount":
        return this.addAccountHTML();
      case "quickConfirm":
        return this.confirmHTML({
          tone: "warn",
          title: "确定要跳过等待吗？",
          body: "开启后会立即提交成绩，记录里的开始和结束时间几乎一样，很容易被看出不正常。",
          cancel: "算了",
          confirm: "仍然开启",
          action: "confirm-quick",
        });
      case "deleteConfirm":
        return this.confirmHTML({
          tone: "danger",
          title: `删除「${esc(this.deleteTarget)}」？`,
          body: "只会从这台电脑上移除，不影响你在小程序里的数据。以后想用可以重新添加。",
          cancel: "取消",
          confirm: "删除",
          action: "confirm-delete",
        });
      case "stopConfirm":
        return this.confirmHTML({
          tone: "danger",
          title: "要停止跑步吗？",
          body:
            this.run.completed > 0
              ? `正在跑的这一次不会计入成绩，已完成的 ${this.run.completed} 次不受影响。`
              : "正在跑的这一次不会计入成绩。",
          cancel: "继续跑",
          confirm: "停止",
          action: "confirm-stop",
        });
      default:
        return "";
    }
  }

  private confirmHTML(o: { tone: "warn" | "danger"; title: string; body: string; cancel: string; confirm: string; action: string }) {
    return `
      <div class="overlay" data-action="modal-backdrop">
        <div class="dialog sm" role="dialog" aria-modal="true">
          <div class="dialog-icon ${o.tone}">${ICON.alert}</div>
          <h3 class="dialog-title">${o.title}</h3>
          <p class="dialog-body">${o.body}</p>
          <div class="dialog-foot">
            <button class="btn btn-secondary" data-action="modal-close">${o.cancel}</button>
            <button class="btn ${o.tone === "danger" ? "btn-danger" : "btn-warn"}" data-action="${o.action}">${o.confirm}</button>
          </div>
        </div>
      </div>
    `;
  }

  private addAccountHTML(): string {
    const f = this.form;
    const mac = isMacOS();
    const gotId = f.userid.trim().length > 0;
    const named = f.name.trim().length > 0;

    if (mac) {
      const certReady = f.macosCertReady;
      const step1State = certReady || gotId ? "done" : "on";
      const step2State = gotId ? "done" : certReady || f.manual ? "on" : "";
      const step3State = gotId ? (named ? "done" : "on") : "";

      const certLine = f.checkingCert
        ? `<span class="status muted"><span class="spinner sm"></span>正在检查本地证书…</span>`
        : certReady
        ? `<span class="status ok">${ICON.check}本地证书已就绪</span>`
        : `<button class="btn btn-secondary btn-sm" data-action="install-macos-cert" ${f.installingCert ? "disabled" : ""}>
             ${f.installingCert ? `<span class="spinner sm"></span>等待系统授权…` : "安装并信任证书"}
           </button>
           <button class="link" data-action="recheck-macos-cert">${ICON.refresh}重新检测</button>
           ${f.certError ? `<div class="field-error">${esc(f.certError)}</div>` : ""}`;

      let macStep2Body: string;
      if (f.manual) {
        macStep2Body = `
          <input id="f-userid" class="input mono" data-form="userid" placeholder="粘贴账号 ID" value="${esc(f.userid)}" spellcheck="false" autocomplete="off" />
          <button class="link" data-action="toggle-manual">改用一键获取</button>`;
      } else if (gotId) {
        macStep2Body = `
          <span class="status ok">${ICON.check}已获取 · <span class="mono">${esc(maskId(f.userid))}</span></span>
          <button class="link" data-action="scan">重新获取</button>`;
      } else if (f.scanning) {
        macStep2Body = `
          <span class="status muted"><span class="spinner sm"></span>正在监听中… 请在微信里打开或刷新「体锻打卡」小程序</span>
          <button class="link" data-action="cancel-macos-capture">取消监听</button>`;
      } else {
        macStep2Body = `
          <button class="btn btn-primary btn-sm" data-action="scan" ${certReady ? "" : "disabled"}>开始监听获取</button>
          <button class="link" data-action="toggle-manual">手动输入</button>
          ${f.scanError ? `<div class="field-error">${esc(f.scanError)}</div>` : ""}`;
      }

      return `
        <div class="overlay" data-action="modal-backdrop">
          <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="add-title">
            <button class="icon-btn dialog-x" data-action="modal-close" aria-label="关闭">${ICON.x}</button>
            <h3 class="dialog-title" id="add-title">添加账号</h3>
            <p class="dialog-body">通过本地临时监听自动获取账号 ID，完成后自动恢复系统代理。</p>

            <ol class="steps">
              <li class="step ${step1State}">
                <span class="step-num"><span class="n">1</span><span class="c">${ICON.check}</span></span>
                <div class="step-main">
                  <div class="step-title">准备本地监听证书（仅首次需要）</div>
                  <div class="step-body wrap">${certLine}</div>
                  ${certReady ? "" : `<p class="step-hint">仅用于解密体锻打卡域名 cpapp.1lesson.cn，其余流量原样透传。</p>`}
                </div>
              </li>
              <li class="step ${step2State}" data-step="id">
                <span class="step-num"><span class="n">2</span><span class="c">${ICON.check}</span></span>
                <div class="step-main">
                  <div class="step-title">读取你的账号</div>
                  <div class="step-body wrap">${macStep2Body}</div>
                </div>
              </li>
              <li class="step ${step3State}" data-step="name">
                <span class="step-num"><span class="n">3</span><span class="c">${ICON.check}</span></span>
                <div class="step-main">
                  <div class="step-title">给账号起个名字</div>
                  <div class="step-body">
                    <input id="f-name" class="input" data-form="name" maxlength="20" placeholder="比如：我自己、室友小王" value="${esc(f.name)}" autocomplete="off" />
                  </div>
                </div>
              </li>
            </ol>

            <div class="dialog-foot">
              <button class="btn btn-secondary" data-action="modal-close">取消</button>
              <button class="btn btn-primary" id="btn-save-account" data-action="save-account" ${gotId && named ? "" : "disabled"}>保存</button>
            </div>
          </div>
        </div>
      `;
    }

    const autoScanSupported = f.wechat?.supported ?? true;
    const wechatOk = f.wechat?.online ?? false;

    if (!autoScanSupported) {
      const idState = gotId ? "done" : "on";
      const nameState = gotId ? (named ? "done" : "on") : "";
      return `
        <div class="overlay" data-action="modal-backdrop">
          <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="add-title">
            <button class="icon-btn dialog-x" data-action="modal-close" aria-label="关闭">${ICON.x}</button>
            <h3 class="dialog-title" id="add-title">添加账号</h3>
            <p class="dialog-body">填写你的账号 ID 并起个名字，保存后下次打开可直接使用。</p>

            <ol class="steps">
              <li class="step ${idState}" data-step="id">
                <span class="step-num"><span class="n">1</span><span class="c">${ICON.check}</span></span>
                <div class="step-main">
                  <div class="step-title">粘贴你的账号 ID</div>
                  <div class="step-body wrap">
                    <input id="f-userid" class="input mono" data-form="userid" placeholder="粘贴账号 ID" value="${esc(f.userid)}" spellcheck="false" autocomplete="off" />
                  </div>
                </div>
              </li>
              <li class="step ${nameState}" data-step="name">
                <span class="step-num"><span class="n">2</span><span class="c">${ICON.check}</span></span>
                <div class="step-main">
                  <div class="step-title">给账号起个名字</div>
                  <div class="step-body">
                    <input id="f-name" class="input" data-form="name" maxlength="20" placeholder="比如：我自己、室友小王" value="${esc(f.name)}" autocomplete="off" />
                  </div>
                </div>
              </li>
            </ol>

            <div class="dialog-foot">
              <button class="btn btn-secondary" data-action="modal-close">取消</button>
              <button class="btn btn-primary" id="btn-save-account" data-action="save-account" ${gotId && named ? "" : "disabled"}>保存</button>
            </div>
          </div>
        </div>
      `;
    }

    const step1State = wechatOk || gotId ? "done" : "on";
    const step2State = gotId ? "done" : wechatOk ? "on" : "";
    const step3State = gotId ? (named ? "done" : "on") : "";

    const wechatLine = f.checkingWechat
      ? `<span class="status muted"><span class="spinner sm"></span>正在查找小程序…</span>`
      : wechatOk
      ? `<span class="status ok">${ICON.check}已找到小程序</span>`
      : `<span class="status muted">还没找到小程序</span>
         <button class="link" data-action="recheck-wechat">${ICON.refresh}重新查找</button>`;

    let step2Body: string;
    if (f.manual) {
      step2Body = `
        <input id="f-userid" class="input mono" data-form="userid" placeholder="粘贴账号 ID" value="${esc(f.userid)}" spellcheck="false" autocomplete="off" />
        <button class="link" data-action="toggle-manual">改用一键获取</button>`;
    } else if (gotId) {
      step2Body = `
        <span class="status ok">${ICON.check}已获取 · <span class="mono">${esc(maskId(f.userid))}</span></span>
        <button class="link" data-action="scan">重新获取</button>`;
    } else {
      step2Body = `
        <button class="btn btn-primary btn-sm" data-action="scan" ${f.scanning ? "disabled" : ""}>
          ${f.scanning ? `<span class="spinner sm light"></span>正在获取…` : "一键获取"}
        </button>
        <button class="link" data-action="toggle-manual">手动输入</button>
        ${f.scanError ? `<div class="field-error">${esc(f.scanError)}</div>` : ""}`;
    }

    return `
      <div class="overlay" data-action="modal-backdrop">
        <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="add-title">
          <button class="icon-btn dialog-x" data-action="modal-close" aria-label="关闭">${ICON.x}</button>
          <h3 class="dialog-title" id="add-title">添加账号</h3>
          <p class="dialog-body">跟着下面三步做，大约一分钟。</p>

          <ol class="steps">
            <li class="step ${step1State}">
              <span class="step-num"><span class="n">1</span><span class="c">${ICON.check}</span></span>
              <div class="step-main">
                <div class="step-title">在电脑上打开微信，进入「体锻打卡」小程序并登录</div>
                <div class="step-body">${wechatLine}</div>
              </div>
            </li>
            <li class="step ${step2State}" data-step="id">
              <span class="step-num"><span class="n">2</span><span class="c">${ICON.check}</span></span>
              <div class="step-main">
                <div class="step-title">读取你的账号</div>
                <div class="step-body wrap">${step2Body}</div>
              </div>
            </li>
            <li class="step ${step3State}" data-step="name">
              <span class="step-num"><span class="n">3</span><span class="c">${ICON.check}</span></span>
              <div class="step-main">
                <div class="step-title">给账号起个名字</div>
                <div class="step-body">
                  <input id="f-name" class="input" data-form="name" maxlength="20" placeholder="比如：我自己、室友小王" value="${esc(f.name)}" autocomplete="off" />
                </div>
              </div>
            </li>
          </ol>

          <div class="dialog-foot">
            <button class="btn btn-secondary" data-action="modal-close">取消</button>
            <button class="btn btn-primary" id="btn-save-account" data-action="save-account" ${gotId && named ? "" : "disabled"}>保存</button>
          </div>
        </div>
      </div>
    `;
  }

  /* ============================== 事件 ============================== */

  private bindGlobalEvents() {
    document.addEventListener("click", (e) => this.onClick(e));

    document.addEventListener("change", (e) => {
      const t = e.target as HTMLInputElement;
      if (t.matches(".step-input")) {
        this.setField(t.dataset.field as ConfigField, parseFloat(t.value));
        this.render();
      }
      if (t.matches('[data-action="toggle-quick"]')) {
        if (t.checked) {
          t.checked = false;
          this.modal = "quickConfirm";
          this.renderModal();
        } else {
          this.config.quickMode = false;
          this.saveState();
          this.log("INFO", "已关闭「跳过等待」");
          this.render();
        }
      }
    });

    document.addEventListener("input", (e) => {
      const t = e.target as HTMLInputElement;
      if (t.matches('[data-action="simulation-speed"]')) {
        this.simulationSpeed = clamp(Math.round(Number(t.value) || 1), 1, 20);
        const heading = document.querySelector(".simulation-control-heading strong");
        if (heading) heading.textContent = `${this.simulationSpeed}×`;
        const statusEl = document.querySelector(".run-status.waiting");
        if (statusEl && this.page === "simulation" && !this.simulationPaused) {
          statusEl.textContent = `本地轨迹回放 · ${this.simulationSpeed}×`;
        }
        return;
      }
      const key = t.dataset.form as "name" | "userid" | undefined;
      if (!key) return;
      this.form[key] = t.value;
      // 只改保存按钮和步骤状态，不重绘输入框（否则会打断中文输入法）
      const gotId = this.form.userid.trim().length > 0;
      const named = this.form.name.trim().length > 0;
      const save = document.getElementById("btn-save-account") as HTMLButtonElement | null;
      if (save) save.disabled = !(gotId && named);
      const idStep = document.querySelector<HTMLElement>('.steps .step[data-step="id"]');
      const nameStep = document.querySelector<HTMLElement>('.steps .step[data-step="name"]');
      if (idStep && this.form.manual) idStep.className = `step ${gotId ? "done" : "on"}`;
      if (nameStep) nameStep.className = `step ${gotId ? (named ? "done" : "on") : ""}`;
    });

    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        if (this.modal) {
          this.closeModal();
        } else if (this.accountMenuOpen) {
          this.accountMenuOpen = false;
          this.render();
        }
      }
      if (e.key === "Enter") {
        const t = e.target as HTMLElement;
        if (t.matches(".step-input")) (t as HTMLInputElement).blur();
        if (this.modal === "addAccount" && t.matches("[data-form]")) this.saveAccount();
      }
    });
  }

  private onClick(e: MouseEvent) {
    const target = e.target as HTMLElement;

    if (this.accountMenuOpen && !target.closest("#acc-picker")) {
      this.accountMenuOpen = false;
      this.render();
    }

    const el = target.closest<HTMLElement>("[data-action]");
    if (!el) return;
    const action = el.dataset.action!;
    const index = Number(el.dataset.index);

    // 点到遮罩本身才关闭
    if (action === "modal-backdrop") {
      if (target === el && this.modal !== "addAccount") {
        this.modal = null;
        this.renderModal();
      }
      return;
    }
    if (action === "toggle-quick") return; // 由 change 事件处理

    switch (action) {
      case "win-min":
        windowControls.minimize();
        break;
      case "win-max":
        windowControls.toggleMaximize();
        break;
      case "win-close":
        if (this.running) {
          if (this.page === "simulation") {
            this.stopSimulation();
            windowControls.close();
          } else {
            this.modal = "stopConfirm";
            this.renderModal();
          }
        } else windowControls.close();
        break;

      case "nav": {
        if (this.running) return;
        const page = el.dataset.page as Page;
        this.page = page;
        this.result = null;
        this.render();
        break;
      }
      case "recheck-net":
        this.checkNetwork(false);
        break;

      case "toggle-account-menu":
        this.accountMenuOpen = !this.accountMenuOpen;
        this.render();
        break;
      case "select-account": {
        if (target.closest('[data-action="ask-delete"]')) return;
        const acc = this.accounts[index];
        if (!acc) return;
        this.selectedName = acc.name;
        this.accountMenuOpen = false;
        this.saveState();
        this.log("INFO", `切换到账号「${acc.name}」`);
        this.render();
        break;
      }
      case "ask-delete":
        e.stopPropagation();
        this.deleteTarget = this.accounts[index]?.name ?? "";
        if (!this.deleteTarget) return;
        this.accountMenuOpen = false;
        this.modal = "deleteConfirm";
        this.render();
        break;
      case "add-account":
        this.openAddAccount();
        break;

      case "step": {
        const field = el.dataset.field as ConfigField;
        const dir = Number(el.dataset.dir);
        this.setField(field, this.config[field] + dir * LIMITS[field].step);
        this.render();
        break;
      }
      case "toggle-more":
        this.moreOptionsOpen = !this.moreOptionsOpen;
        this.render();
        break;
      case "start":
        this.startRun();
        break;
      case "start-simulation":
        this.startSimulation();
        break;
      case "simulation-pause":
        this.pauseSimulation();
        break;
      case "simulation-stop":
        this.stopSimulation();
        break;
      case "ask-stop":
        this.modal = "stopConfirm";
        this.renderModal();
        break;

      case "faq":
        this.faqOpen.has(index) ? this.faqOpen.delete(index) : this.faqOpen.add(index);
        this.render();
        break;
      case "export-logs":
        this.exportLogs();
        break;
      case "clear-logs":
        this.clearLogs();
        break;
      case "copy-email":
        this.copy(SUPPORT_EMAIL, "项目地址已复制");
        break;

      case "modal-close":
        this.closeModal();
        break;
      case "recheck-wechat":
        this.checkWechat();
        break;
      case "install-macos-cert":
        this.installMacosCert();
        break;
      case "recheck-macos-cert":
        this.checkMacosCert();
        break;
      case "cancel-macos-capture":
        this.cancelMacosCapture();
        break;
      case "scan":
        this.scanUserId();
        break;
      case "toggle-manual":
        this.form.manual = !this.form.manual;
        this.form.scanError = "";
        this.renderModal();
        if (this.form.manual) document.getElementById("f-userid")?.focus();
        break;
      case "save-account":
        this.saveAccount();
        break;
      case "confirm-quick":
        this.config.quickMode = true;
        this.modal = null;
        this.saveState();
        this.log("WARN", "已开启「跳过等待」");
        this.render();
        break;
      case "confirm-delete":
        this.deleteAccount();
        break;
      case "confirm-stop":
        this.stopRun();
        break;
    }
  }
}

window.addEventListener("DOMContentLoaded", () => new App());
