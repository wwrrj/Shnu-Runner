import { invoke } from "@tauri-apps/api/core";

import type { SimulationTrack } from "./track-map";

export interface AccountItem {
  name: string;
  userid: string;
}

export interface RunConfig {
  minutes: number;
  seconds: number;
  distanceKm: number;
  count: number;
  quickMode: boolean;
  lastSelectedAccount: string;
}

export interface WechatWindowStatus {
  online: boolean;
  pid: number;
  message: string;
}

export interface RouteCheckpoint {
  name: string;
  lat: number;
  lng: number;
}

export interface StartRunResult {
  success: boolean;
  record_id: string;
  retried_random_route: boolean;
  error_message: string;
  checkpoints?: RouteCheckpoint[];
}

export const isTauri = (): boolean =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/**
 * 在浏览器里用 `npm run dev` 预览界面时没有 Rust 后端，
 * 这里给一套假数据，方便调 UI。正式打包后永远走 Tauri。
 */
const mockEnabled = (): boolean => !isTauri() && Boolean((import.meta as any).env?.DEV);

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

const mock: Record<string, (args: any) => Promise<any>> = {
  async load_app_state() {
    const accounts = JSON.parse(localStorage.getItem("shnu_accounts") || "[]");
    const config = JSON.parse(localStorage.getItem("shnu_config") || "null");
    return { accounts, config: config ?? undefined };
  },
  async save_app_state() {},
  async check_network() {
    await wait(200);
    return { online: navigator.onLine, latency_ms: 42 };
  },
  async check_wechat_window() {
    await wait(300);
    return { online: true, pid: 4242, message: "" };
  },
  async scan_wechat_user_id() {
    await wait(1200);
    return "a1b2c3d4e5f60718293a4b5c6d7e8f90";
  },
  async api_start_running_with_retry() {
    await wait(700);
    return {
      success: true,
      record_id: String(100000 + Math.floor(Math.random() * 9000)),
      retried_random_route: false,
      error_message: "",
      checkpoints: [],
    };
  },
  async api_save_running_data() {
    await wait(120);
    return true;
  },
  async api_sign_in_checkpoint() {
    await wait(350);
    return true;
  },
  async api_finish_running() {
    await wait(500);
    return true;
  },
  async get_simulation_track() {
    const bundled = await import("./simulation-route.json");
    return bundled.default as SimulationTrack;
  },
  async append_log() {},
  async clear_logs() {},
  async export_logs_to_file() {
    return "C:\\Users\\you\\Documents\\shnurunning_logs_preview.txt";
  },
};

export async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (isTauri()) return invoke<T>(cmd, args);
  if (mockEnabled() && mock[cmd]) return mock[cmd](args) as Promise<T>;
  throw new Error("请在 Windows 客户端中使用这个功能");
}

/* ---------- 自定义标题栏的窗口控制 ---------- */
async function currentWindow() {
  const mod = await import("@tauri-apps/api/window");
  return mod.getCurrentWindow();
}

export const windowControls = {
  async minimize() {
    if (isTauri()) (await currentWindow()).minimize();
  },
  async toggleMaximize() {
    if (isTauri()) (await currentWindow()).toggleMaximize();
  },
  async close() {
    if (isTauri()) (await currentWindow()).close();
  },
  async isMaximized(): Promise<boolean> {
    if (!isTauri()) return false;
    return (await currentWindow()).isMaximized();
  },
  async onResized(cb: () => void) {
    if (isTauri()) (await currentWindow()).onResized(cb);
  },
};
