import { spawn } from "node:child_process";
import { createServer } from "node:http";
import { existsSync } from "node:fs";
import { mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { createServer as createNetServer } from "node:net";
import { tmpdir } from "node:os";
import { extname, join, resolve, sep } from "node:path";

const root = resolve("apps/desktop/dist");
const edgeCandidates = [
  process.env.UAW_BROWSER_PATH,
  "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
  "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
].filter(Boolean);
const browserPath = edgeCandidates.find((candidate) => existsSync(candidate));
if (!browserPath) throw new Error("Microsoft Edge or Chromium was not found. Set UAW_BROWSER_PATH.");
if (!existsSync(join(root, "index.html"))) throw new Error("Run npm --prefix apps/desktop run build before this check.");

const screenshotDir = process.argv.includes("--screenshots")
  ? resolve(process.argv[process.argv.indexOf("--screenshots") + 1])
  : null;

const mime = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".ttf": "font/ttf",
  ".png": "image/png",
  ".webm": "video/webm",
};

function freePort() {
  return new Promise((resolvePort, reject) => {
    const server = createNetServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      server.close(() => resolvePort(typeof address === "object" && address ? address.port : 0));
    });
  });
}

function staticServer() {
  return createServer(async (request, response) => {
    try {
      const pathname = decodeURIComponent(new URL(request.url ?? "/", "http://127.0.0.1").pathname);
      if (pathname === "/favicon.ico") {
        response.writeHead(204);
        response.end();
        return;
      }
      const file = resolve(root, "." + (pathname === "/" ? "/index.html" : pathname));
      if (file !== root && !file.startsWith(root + sep)) throw new Error("forbidden");
      const body = await readFile(file);
      response.writeHead(200, { "content-type": mime[extname(file)] ?? "application/octet-stream", "cache-control": "no-store" });
      response.end(body);
    } catch {
      response.writeHead(404);
      response.end("not found");
    }
  });
}

const delay = (ms) => new Promise((resolveDelay) => setTimeout(resolveDelay, ms));

class Cdp {
  constructor(url) {
    this.nextId = 1;
    this.pending = new Map();
    this.listeners = new Map();
    this.socket = new WebSocket(url);
    this.ready = new Promise((resolveReady, rejectReady) => {
      this.socket.addEventListener("open", resolveReady, { once: true });
      this.socket.addEventListener("error", rejectReady, { once: true });
    });
    this.socket.addEventListener("message", (event) => {
      const message = JSON.parse(String(event.data));
      if (message.id) {
        const pending = this.pending.get(message.id);
        if (!pending) return;
        this.pending.delete(message.id);
        if (message.error) pending.reject(new Error(message.error.message));
        else pending.resolve(message.result);
      } else if (message.method) {
        for (const listener of this.listeners.get(message.method) ?? []) listener(message.params);
      }
    });
  }
  async send(method, params = {}) {
    await this.ready;
    const id = this.nextId++;
    return new Promise((resolveCall, rejectCall) => {
      this.pending.set(id, { resolve: resolveCall, reject: rejectCall });
      this.socket.send(JSON.stringify({ id, method, params }));
    });
  }
  on(method, listener) {
    if (!this.listeners.has(method)) this.listeners.set(method, []);
    this.listeners.get(method).push(listener);
  }
  close() { this.socket.close(); }
}

const mockSource = `
(() => {
  const now = Date.now();
  const providers = [
    { id: 1, name: "Ollama Local", mode: "local", kind: "ollama", base_url: "http://127.0.0.1:11434", default_model: "qwen2.5:7b", enabled: true, has_api_key: false },
    { id: 2, name: "OpenAI", mode: "cloud", kind: "openai_compatible", base_url: "https://api.openai.com/v1", default_model: "gpt-4.1-mini", enabled: true, has_api_key: true },
  ];
  const conversations = [
    { id: 1, title: "Идея зимней открытки", mode: "local", provider_id: 1, provider_name: "Ollama Local", model: "qwen2.5:7b", system_prompt: "", temperature: 0.7, max_tokens: 2048, context_tokens: 8192, updated_at_unix_ms: now },
  ];
  const messages = [
    { id: 1, conversation_id: 1, role: "user", content: "Придумай идею зимней открытки и опиши, что на ней будет.", status: "complete", error: null, created_at_unix_ms: now - 2000 },
    { id: 2, conversation_id: 1, role: "assistant", content: "На открытке — домик у заснеженного озера, тёплый свет в окнах и большое зимнее небо. Внизу можно добавить короткое пожелание.", status: "complete", error: null, created_at_unix_ms: now - 1000 },
  ];
  const tasks = [
    { id: 7, goal: "Подготовить сводку по проекту", status: "running", plan: { steps: [{ title: "Собрать данные" }] }, result: null, error: null, mode: "local", provider_id: 1, recovery_count: 0, recovery_pending: false, checkpoints: [], created_at_unix_ms: now - 5000, updated_at_unix_ms: now - 500 },
    { id: 8, goal: "Проверить документы", status: "awaiting_confirmation", plan: { steps: [{ title: "Открыть файл" }] }, result: null, error: null, mode: "local", provider_id: 1, recovery_count: 0, recovery_pending: false, checkpoints: [], created_at_unix_ms: now - 4000, updated_at_unix_ms: now - 400 },
  ];
  const jobs = [
    { id: 32, label: "Зимний домик у озера", kind: "image", status: "completed", prompt_id: "mock-image", parameters: { prompt: "Зимний домик у озера, тёплый свет в окнах, мягкий снег", negative_prompt: "", width: 768, height: 768, steps: 20, cfg_scale: 7, seed: 42 }, provenance: null, outputs: { files: [{ relative_path: "media/comfy/mock-image/45/UAW/image_00001_.png", node_id: "45", content_type: "image/png", bytes: 245760 }] }, error: null, attempts: 1, created_at_unix_ms: now - 8000, started_at_unix_ms: now - 7500, finished_at_unix_ms: now - 3000, updated_at_unix_ms: now - 3000 },
    { id: 31, label: "Векторный постер", kind: "image", status: "running", prompt_id: "mock-prompt", parameters: { prompt: "Векторный постер", width: 512, height: 512, steps: 20, cfg_scale: 7, seed: 17 }, provenance: null, outputs: null, error: null, attempts: 1, created_at_unix_ms: now - 3000, started_at_unix_ms: now - 2500, finished_at_unix_ms: null, updated_at_unix_ms: now - 300 },
  ];
  const imageCatalog = {
    schema_version: "1",
    recommended_id: "sd15-fp16",
    models: [{ id: "sd15-fp16", name: "Stable Diffusion 1.5 FP16", description: "Компактная модель для иллюстраций, портретов и фонов.", file_name: "v1-5-pruned-emaonly-fp16.safetensors", homepage: "https://huggingface.co/", license: "CreativeML OpenRAIL-M", sha256: "abcdef0123456789", size_bytes: 2130444288, min_ram_bytes: 8589934592, recommended_vram_bytes: 4294967296, recommended_width: 512, recommended_height: 512, installed: true, integrity: "ok", compatible: true, resource_state: "ready", resource_note: "Модель готова к локальной генерации.", recommended: true }],
  };
  const comfyEngine = { id: "comfyui", lifecycle: "running", installed: true, executable: null, endpoint: "http://127.0.0.1:8188", pid: 1234, started_at_unix_ms: now - 6000, detail: "Локальный ComfyUI готов.", log_tail: [] };
  const p6 = { permission_mode: "confirm", domains: ["127.0.0.1"], apps: ["notepad.exe"], sessions: [{ id: 1, kind: "browser", target: "http://127.0.0.1:43123/", status: "active", summary: "http://127.0.0.1:43123/", created_at_unix_ms: now - 2000, updated_at_unix_ms: now - 500 }], audit: [{ id: 1, session_id: 1, action: "observe", target: null, status: "completed", detail: null, created_at_unix_ms: now - 400 }], pending_count: 0 };
  const music = {
    engine: { id: "acestep", lifecycle: "running", installed: true, endpoint: "http://127.0.0.1:8001", pid: 1234, detail: "ACE-Step 1.5 готов. Генерация идёт только на этом компьютере.", log_tail: [], home: "C:\\\\Users\\\\mock\\\\UAW\\\\engines\\\\acestep", model_profile: "acestep-v15-turbo + acestep-5Hz-lm-0.6B", model_license: "MIT" },
    jobs: [
      { id: 41, label: "Тихий утренний инструментал", kind: "instrumental", status: "completed", error: null, error_code: null, parameters: { kind: "instrumental", prompt: "warm acoustic guitar", lyrics: "", duration_seconds: 30, language: "en", seed: 42, steps: 8, cover_strength: null, repaint_start_seconds: null, repaint_end_seconds: null, source_audio: null, rights_confirmed: false, timeout_seconds: 900 }, provenance: { dit_model: "acestep-v15-turbo", engine_version: "1.5.0", engine_commit: "2e59c9d00d62c86ddb3d3b779203a20663f001f7", license: "MIT", seed: 42, steps: 8 }, outputs: { wav: { relative_path: "media/music/jobs/41/source.wav", bytes: 512000, sha256: "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90" }, exports: [] }, created_at_unix_ms: now - 5000, started_at_unix_ms: now - 4800, finished_at_unix_ms: now - 1000, updated_at_unix_ms: now - 1000 },
    ],
    profile: "acestep-v15-turbo + acestep-5Hz-lm-0.6B",
    license: "MIT",
    supported_kinds: ["song", "instrumental", "cover", "repaint", "continue"],
    unsupported_kinds: ["vocal_to_bgm"],
    max_duration_seconds: 300,
    min_vram_gib: 6,
  };
  const video = {
    overview: {
      profile: "Wan2.2 TI2V-5B FP16 · ComfyUI 0.49.0",
      workflow: "native-wan22-ti2v-5b-v1",
      license: "Apache-2.0",
      supported_kinds: ["text_to_video", "image_to_video"],
      unsupported_kinds: ["video_extension", "audio_generation"],
      model: { recommended_id: "wan22-ti2v-5b-fp16", models: [{ id: "wan22-ti2v-5b-fp16", name: "Wan2.2 TI2V-5B FP16", description: "Нативный workflow ComfyUI для текста и изображения в видео.", homepage: "https://huggingface.co/Comfy-Org/Wan_2.2_ComfyUI_Repackaged", license: "Apache-2.0", min_ram_bytes: 17179869184, min_vram_bytes: 7864320000, recommended_width: 512, recommended_height: 512, default_frames: 25, default_fps: 24, size_bytes: 18144966705, installed: true, integrity: "ok", compatible: true, resource_state: "ready", resource_note: "Видеопамяти 7,8 ГБ достаточно для штатного offload.", files: [{ role: "diffusion", label: "Диффузионная модель Wan2.2 TI2V-5B", file_name: "wan2.2_ti2v_5B_fp16.safetensors", sha256: "456f901338bd9ead", size_bytes: 9999658848, installed: true, integrity: "ok" }, { role: "vae", label: "VAE Wan2.2", file_name: "wan2.2_vae.safetensors", sha256: "e40321bd36b97099", size_bytes: 1409400960, installed: true, integrity: "ok" }, { role: "text_encoder", label: "Текстовый энкодер UMT5 XXL FP8", file_name: "umt5_xxl_fp8_e4m3fn_scaled.safetensors", sha256: "c3355d30191f1f06", size_bytes: 6735906897, installed: true, integrity: "ok" }] }] },
      jobs: [{ id: 52, label: "Wan2.2 TI2V-5B FP16 · 512×512 · 25 кадр. · 20 шаг.", kind: "video", status: "completed", prompt_id: "mock-video", parameters: { kind: "text_to_video", prompt: "Красный бумажный кораблик плывёт по луже", negative_prompt: "", width: 512, height: 512, fps: 24, frames: 25, steps: 20, cfg_scale: 5, seed: 42, source_image: null }, provenance: { model_name: "Wan2.2 TI2V-5B FP16", engine: { name: "ComfyUI", version: "0.49.0" }, workflow_sha256: "abcdef0123456789abcdef0123456789", license: "Apache-2.0", local_only: true, models: [{ role: "diffusion", file_name: "wan2.2_ti2v_5B_fp16.safetensors", sha256: "456f901338bd9ead" }] }, outputs: { files: [{ relative_path: "media/comfy/mock-video/47/UAW/video_00001_.webm", content_type: "video/webm", bytes: 1250000, node_id: "47" }], exports: [{ format: "mp4", relative_path: "media/video/jobs/52/export.mp4", bytes: 930000, decode_verified: true, probe: { streams: [{ codec_name: "h264", width: 512, height: 512, nb_frames: "25" }], format: { duration: "1.041667" } } }] }, error: null, attempts: 1, created_at_unix_ms: now - 5000, started_at_unix_ms: now - 4500, finished_at_unix_ms: now - 1000, updated_at_unix_ms: now - 1000 }],
    },
    engine: { id: "comfyui", lifecycle: "running", installed: true, executable: null, endpoint: "http://127.0.0.1:8188", pid: 1234, started_at_unix_ms: now - 6000, detail: "Локальный ComfyUI готов.", log_tail: [] },
    media: { available: true, executable: "ffmpeg.exe", version: "ffmpeg version 9.0.2" },
  };
  const plateValidation = { kind: "parametric", units: "mm", vertices: 452, faces: 904, watertight: true, is_volume: true, degenerate_faces: 0, euler_number: 2, mesh_volume_mm3: 19452.79, brep_volume_mm3: 19452.8, extents_mm: [80, 50, 5], expected_extents_mm: [80, 50, 5], step_solids: 1, step_volume_mm3: 19452.8, step_valid: true, tolerance_mm: 0.15, volume_tolerance_ratio: 0.01 };
  let storageLocation = { active_root: "D:/UAW", program_dir: "D:/UAW", settings_file: "D:/UAW/config/uaw.json", manual_root: null, pending_root: "D:/UAW", source: "portable", legacy_root: null, restart_required: false, warning: null };
  let storageMigrationJournal = null;
  let storageInventory = null;
  let storageCleanupDone = false;
  let dialogOpenResult = "D:/UAW-moved";
  const mockStorageInventory = () => ({ root: "D:/UAW", generated_at_unix_ms: now, total_bytes: 43128247635, total_files: 166875, candidates: [{ id: "sandbox-tmp/FreeCAD", category: "temp", bytes: 5242880, files: 12, modified_at_unix_ms: now, reason: "Временные файлы песочницы движков и конвертации" }, { id: "downloads/OllamaSetup.exe", category: "downloads", bytes: 1048576, files: 1, modified_at_unix_ms: now, reason: "Старый скачанный файл или установщик старше 7 дней" }], candidates_bytes: 6291456, duplicates: [{ bytes: 1048576, files: ["sandbox-tmp/a.bin", "cache/a.bin"], wasted_bytes: 1048576 }], duplicates_wasted_bytes: 1048576 });
  window.__UAW_MOCK_STORAGE__ = {
    setLocation(value) { storageLocation = value; },
    setJournal(value) { storageMigrationJournal = value; },
  };
  let appUpdateStatus = { schema_version: 1, current_version: "1.1.0", source_url: "https://github.com/elaskmedia/UAW/releases/latest/download/latest.json", checked_at_unix_ms: null, available_version: null, notes: null, last_error: null };
  let appUpdateCheckResult = null;
  window.__UAW_MOCK_APP_UPDATE__ = {
    setCheckResult(value) { appUpdateCheckResult = value; },
  };
  const cad = {
    engines: [
      { id: "blender", name: "Blender", role: "Конвертация STL, OBJ и GLB в изолированном процессе", license: "GPL-3.0", required_version: "4.5.12", installed: true, compatible: true, version: "4.5.12", detail: "Blender 4.5.12 готов: конвертация выполняется в restricted-песочнице.", executable: "C:\\\\Users\\\\mock\\\\UAW\\\\engines\\\\blender\\\\blender.exe" },
      { id: "freecad", name: "FreeCADCmd", role: "Экспорт документов FCStd в STEP в изолированном процессе", license: "LGPL-2.1", required_version: "26.3", installed: true, compatible: true, version: "26.3.0", detail: "FreeCADCmd 26.3.0 готов: экспорт выполняется в restricted-песочнице.", executable: "C:\\\\Users\\\\mock\\\\UAW\\\\engines\\\\freecad\\\\bin\\\\freecadcmd.exe" },
      { id: "cadquery", name: "CadQuery", role: "Параметрические детали STEP/STL и проверка геометрии trimesh", license: "Apache-2.0", required_version: "CadQuery 2.8.0 · trimesh 5.2.6", installed: true, compatible: true, version: "CadQuery 2.8.0 · OCP 7.9.3.1.1 · trimesh 5.2.6 · NumPy 2.5.5", detail: "CadQuery и trimesh закреплённых версий готовы.", executable: "C:\\\\Users\\\\mock\\\\UAW\\\\engines\\\\cadquery\\\\venv\\\\Scripts\\\\python.exe" },
    ],
    templates: [
      { id: "mounting_plate", name: "Монтажная пластина", description: "Пластина со скруглёнными углами и четырьмя крепёжными отверстиями. Размеры задаются в миллиметрах.", defaults: { template: "mounting_plate", width: 80, depth: 50, thickness: 5, corner_radius: 6, hole_diameter: 5, hole_inset: 10 }, license: "Apache-2.0", script_sha256: "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789" },
      { id: "l_bracket", name: "Крепёжный кронштейн", description: "Г-образный кронштейн: основание с двумя отверстиями и вертикальная стенка с одним отверстием.", defaults: { template: "l_bracket", width: 60, depth: 40, height: 50, thickness: 5, base_hole_diameter: 4, wall_hole_diameter: 4, hole_inset: 10 }, license: "Apache-2.0", script_sha256: "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789" },
    ],
    jobs: [
      { id: 61, kind: "parametric", template: "mounting_plate", label: "Монтажная пластина · 80×50×5 мм", status: "completed", parameters: { template: "mounting_plate", width: 80, depth: 50, thickness: 5, corner_radius: 6, hole_diameter: 5, hole_inset: 10 }, provenance: { engine: { name: "CadQuery", version: "2.8.0", cadquery_ocp: "7.9.3.1.1" }, validator: { name: "trimesh", version: "5.2.6" }, template: "mounting_plate", script_sha256: "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789", license: "Apache-2.0", units: "mm", local_only: true, sandbox: "restricted-lua-low-integrity" }, outputs: { files: [{ role: "step", file_name: "mounting_plate.step", relative_path: "media/cad/jobs/61/mounting_plate.step", bytes: 29000, sha256: "1111111111111111aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }, { role: "stl", file_name: "mounting_plate.stl", relative_path: "media/cad/jobs/61/mounting_plate.stl", bytes: 180000, sha256: "2222222222222222bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" }, { role: "report", file_name: "validation.json", relative_path: "media/cad/jobs/61/validation.json", bytes: 900, sha256: "3333333333333333" }], validation: plateValidation }, validation: plateValidation, error: null, error_code: null, created_at_unix_ms: now - 6000, started_at_unix_ms: now - 5800, finished_at_unix_ms: now - 4200, updated_at_unix_ms: now - 4200 },
      { id: 62, kind: "blender_convert", template: null, label: "Blender · STL → GLB · bracket.stl", status: "completed", parameters: { source: "media/cad/inputs/bracket.stl", source_kind: "stl", target_kind: "glb" }, provenance: { engine: { name: "Blender", version: "4.5.12" }, validator: { name: "trimesh", version: "5.2.6" }, license: "GPL-3.0", source: { relative_path: "media/cad/inputs/bracket.stl", sha256: "4444444444444444", bytes: 120000 }, conversion: { from: "stl", to: "glb" }, units: "mm", local_only: true, sandbox: "restricted-lua-low-integrity" }, outputs: { files: [{ role: "mesh", file_name: "bracket.glb", relative_path: "media/cad/jobs/62/bracket.glb", bytes: 96000, sha256: "5555555555555555666666666666666666666666666666666666666666666666" }], validation: { kind: "mesh", units: "mm", vertices: 120, faces: 236, watertight: true, is_volume: true, degenerate_faces: 0, euler_number: 2, mesh_volume_mm3: 25311.5, brep_volume_mm3: null, extents_mm: [60, 50, 40], expected_extents_mm: null, step_solids: null, step_volume_mm3: null, step_valid: null, tolerance_mm: 0.15, volume_tolerance_ratio: 0.01 } }, validation: null, error: null, error_code: null, created_at_unix_ms: now - 5000, started_at_unix_ms: now - 4800, finished_at_unix_ms: now - 3500, updated_at_unix_ms: now - 3500 },
      { id: 63, kind: "freecad_step", template: null, label: "FreeCADCmd · FCStd → STEP · cube.FCStd", status: "queued", parameters: { source: "media/cad/inputs/cube.fcstd", source_kind: "fcstd", target_kind: "step" }, provenance: { engine: { name: "FreeCADCmd", version: "26.3.0" }, validator: { name: "CadQuery/OCCT", version: "2.8.0" }, license: "LGPL-2.1", source: { relative_path: "media/cad/inputs/cube.fcstd", sha256: "7777777777777777", bytes: 2458 }, conversion: { from: "fcstd", to: "step" }, units: "mm", local_only: true, sandbox: "restricted-lua-low-integrity" }, outputs: null, validation: null, error: null, error_code: null, created_at_unix_ms: now - 1000, started_at_unix_ms: null, finished_at_unix_ms: null, updated_at_unix_ms: now - 1000 },
    ],
    input_formats: ["stl", "obj", "glb", "fcstd"],
    blender_targets: ["stl", "obj", "glb"],
  };
  // Runtime setup (stage 1): both runtimes are presented as installed by
  // default so the existing music and CAD checks keep their engine state.
  const runtimeSetup = {
    acestep: { kind: "acestep", state: "ready", installed: true, integrity: "ok", removable: true, detail: "ACE-Step 1.5 готов: движок и 25 файлов весов проверены по SHA-256.", license: "MIT", version: "ACE-Step 1.5 · turbo + LM 0.6B", path: "D:/UAW/engines/acestep/ace-portable", total_files: 25, ready_files: 25, download_total_bytes: 10115476414, download_remaining_bytes: 0, min_free_bytes: 0, min_ram_bytes: 17179869184, min_vram_bytes: 6442450944, parts: [] },
    cadquery: { kind: "cadquery", state: "ready", installed: true, integrity: "ok", removable: true, detail: "CadQuery 2.8.0 · OCP 7.9.3.1.1 · trimesh 5.2.6 · NumPy 2.5.5. Среда CadQuery готова к построению деталей.", license: "Apache-2.0 · MIT", version: "CadQuery 2.8.0 · trimesh 5.2.6", path: "D:/UAW/engines/cadquery/venv", total_files: 1, ready_files: 1, download_total_bytes: 0, download_remaining_bytes: 0, min_free_bytes: 3221225472, min_ram_bytes: 0, min_vram_bytes: 0, parts: [] },
  };
  window.__UAW_MOCK_RUNTIME__ = runtimeSetup;
  const localModelLocation = (kind) => ({
    kind,
    directories: [{ label: "Папка UAW", path: "D:/UAW/models/" + kind }],
    accepted: [kind === "text" ? ".gguf" : ".safetensors"],
    hint: "Положите сюда уже скачанный файл модели и нажмите «Обновить».",
    engine_installed: true,
  });
  const localModelRecord = (kind, name, extra = {}) => ({
    id: "custom-" + kind + "-demo",
    kind,
    name,
    custom: true,
    status: "ready",
    compatible: true,
    hidden: false,
    reason: null,
    file_name: name + "." + (kind === "text" ? "gguf" : "safetensors"),
    relative_path: "models/" + kind + "/" + name,
    path: "D:/UAW/models/" + kind + "/" + name + "." + (kind === "text" ? "gguf" : "safetensors"),
    size_bytes: 2147483648,
    modified_at_unix_ms: now - 5000,
    sha256: "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
    discovered_at_unix_ms: now - 4000,
    verified_at_unix_ms: now - 3000,
    files: [],
    ollama_model: null,
    ...extra,
  });
  const localModels = {
    image: [localModelRecord("image", "my-style")],
    video: [localModelRecord("video", "Wan2.2 TI2V-5B — свои файлы", { id: "custom-video-wan22-ti2v-5b-fp16" })],
    music: [localModelRecord("music", "ACE-Step 1.5 turbo — свои веса")],
    cad: [localModelRecord("cad", "bracket.stl")],
    text: [localModelRecord("text", "my-qwen")],
  };
  const localView = (kind) => ({ kind, location: localModelLocation(kind), models: localModels[kind] ?? [], scanned_at_unix_ms: now });
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__UAW_MOCK_DIAGNOSTICS__ = { lastInput: null };
  window.__TAURI_INTERNALS__ = {
    transformCallback() { return 1; },
    unregisterCallback() {},
    convertFileSrc(value) { return value; },
    async invoke(command, args) {
      switch (command) {
        case "p1_list_providers": return providers;
        case "p1_list_conversations": return conversations;
        case "p1_generation_settings": return { temperature: 0.7, max_tokens: 2048 };
        case "p1_messages": return messages;
        case "p1_generate_text": return { text: "[Verse]\\nСнег ложится на окно,\\nВ доме тихо и тепло.\\n[Chorus]\\nПусть огни горят всю ночь,\\nИ зима уходит прочь.", provider_id: 1, provider_name: "Ollama Local", model: "qwen2.5:7b" };
        case "p1_ollama_model_catalog": return { recommended_id: "qwen2.5:7b", ollama_running: true, installed_models: ["qwen2.5:7b"], entries: [{ id: "qwen2.5:7b", display_name: "Qwen2.5 7B", parameters: "7B", size_bytes: 4683074048, min_ram_bytes: 8589934592, recommended_vram_bytes: 5368709120, source_url: "https://ollama.com/library/qwen2.5", recommended: true, installed: true, custom: false, path: null, sha256: null }] };
        case "p2_list_tools": return [{ name: "project.list", description: "Список файлов проекта", permission: "allow" }];
        case "p2_permission_mode": return "confirm";
        case "p2_list_tasks": return tasks;
        case "p5_comfy_jobs": return jobs;
        case "p5_image_model_catalog": return imageCatalog;
        case "p5_comfy_preview": return 'data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%20viewBox=%220%200%20800%20600%22%3E%3Cdefs%3E%3ClinearGradient%20id=%22s%22%20x1=%220%22%20y1=%220%22%20x2=%220%22%20y2=%221%22%3E%3Cstop%20offset=%220%22%20stop-color=%22%2317233f%22/%3E%3Cstop%20offset=%22.6%22%20stop-color=%22%238a6079%22/%3E%3Cstop%20offset=%221%22%20stop-color=%22%23e8b87d%22/%3E%3C/linearGradient%3E%3C/defs%3E%3Crect%20width=%22800%22%20height=%22600%22%20fill=%22url(%23s)%22/%3E%3Ccircle%20cx=%22620%22%20cy=%22130%22%20r=%2242%22%20fill=%22%23ffe8b4%22/%3E%3Cpath%20d=%22M0%20430%20170%20300l120%2090%20120-150%20190%20190%20100-80%20100%2080v170H0z%22%20fill=%22%23111a2d%22/%3E%3Cpath%20d=%22M260%20430h280v100H260z%22%20fill=%22%232a1c20%22/%3E%3Cpath%20d=%22M235%20435%20400%20320l165%20115z%22%20fill=%22%23d9c2b0%22/%3E%3Crect%20x=%22365%22%20y=%22470%22%20width=%2270%22%20height=%2260%22%20fill=%22%23f6c774%22/%3E%3C/svg%3E';
        case "p5_catalog_status": return { source_configured: false, source_url: null, active_source: "local", catalog_version: 0, generated_at: null, checked_at_unix_ms: null, last_error: null, updates: [] };
        case "p10_app_update_status": return appUpdateStatus;
        case "p10_app_update_check":
          if (appUpdateCheckResult) {
            appUpdateStatus = { ...appUpdateStatus, checked_at_unix_ms: now, ...appUpdateCheckResult };
            return appUpdateStatus;
          }
          appUpdateStatus = { ...appUpdateStatus, checked_at_unix_ms: now, available_version: "1.0.3", notes: "Подписанное обновление с проверкой версии и безопасной установкой.", last_error: null };
          return appUpdateStatus;
        case "p10_app_update_install": return null;
        case "diagnostics_system_check": return {
          schema_version: 1, generated_at_unix_ms: now, status: "blocked",
          checks: [
            { id: "windows", label: "Windows", status: "ok", detail: "Windows 11 · x64" },
            { id: "driver", label: "Видеодрайвер", status: "ok", detail: "Test GPU: 32.0.15.1" },
            { id: "memory", label: "Оперативная память", status: "ok", detail: "Всего 32,0 ГиБ" },
            { id: "storage", label: "Свободное место", status: "ok", detail: "Свободно 120,0 ГиБ" },
            { id: "engine-ffmpeg", label: "FFmpeg", status: "blocked", detail: "Не установлен" },
          ],
          blockers: ["FFmpeg: Не установлен"],
        };
        case "diagnostics_preview":
        case "diagnostics_capture_error":
        case "diagnostics_save": {
          window.__UAW_MOCK_DIAGNOSTICS__.lastInput = args?.input;
          const report = {
            schema_version: 1,
            generated_at_unix_ms: now,
            timezone_utc_offset_minutes: 0,
            app: { version: "1.1.0", build: "browser-mock", operating_system: "Windows" },
            error: { code: args?.input?.code ?? "ui.error", message: args?.input?.message ?? "Ошибка", component: args?.input?.component ?? "ui" },
            system: args?.input?.include_hardware === false ? null : { os: "Windows 11", ram_bytes: 34359738368 },
            events: args?.input?.include_logs === false ? null : [{ level: "error", component: "ui", event: args?.input?.code ?? "ui.error" }],
          };
          const markdown = "# Отчёт об ошибке UAW\\n\\nСхема: 1\\n\\nВерсия: 1.1.0 (сборка browser-mock)\\n\\n## Ошибка\\n\\n- Код: " + report.error.code + "\\n- Компонент: " + report.error.component + "\\n- Описание: " + report.error.message + "\\n\\n## Машиночитаемая часть (JSON)\\n\\n    " + JSON.stringify(report);
          const bundle = { report, markdown };
          return command === "diagnostics_save" || command === "diagnostics_capture_error" ? { ...bundle, file_name: "report-mock.json" } : bundle;
        }
        case "p5_comfy_capability": return null;
        case "p4_comfy_engine_status": return comfyEngine;
        case "backup_take_notice": return null;
        case "p6_overview": return p6;
        case "p6_observe": return { kind: "browser", summary: { url: "http://127.0.0.1:43123/", title: "UAW P6 Local" }, text: "UAW control smoke", elements: [{ ref: "e1", role: "button", name: "Run local action", value: "", enabled: true }], fingerprint: "mock" };
        case "p6_propose_action": return { status: "confirmation_required", approval_id: "p6-mock", message: "Нажать элемент e1 в сессии 1", result: null };
        case "p6_confirm_action": p6.audit.unshift({ id: 2, session_id: 1, action: "click", target: "e1", status: args?.approve ? "completed" : "rejected", detail: null, created_at_unix_ms: now }); return { status: args?.approve ? "completed" : "rejected", approval_id: null, message: args?.approve ? "Действие выполнено и проверено" : "Операция отклонена пользователем", result: { verified: true } };
        case "p6_close_session": p6.sessions[0].status = "closed"; return null;
        case "p6_add_domain": if (!p6.domains.includes(args.value)) p6.domains.push(args.value); return args.value;
        case "p6_remove_domain": p6.domains = p6.domains.filter((value) => value !== args.value); return null;
        case "p6_add_app": if (!p6.apps.includes(args.value)) p6.apps.push(args.value); return args.value;
        case "p6_remove_app": p6.apps = p6.apps.filter((value) => value !== args.value); return null;
        case "p7_music_overview": return music;
        case "p7_music_inputs": return [];
        case "runtime_setup_status": return runtimeSetup[args?.kind] ?? null;
        case "runtime_setup_install": {
          const current = runtimeSetup[args?.kind];
          if (current) { current.state = "ready"; current.installed = true; current.integrity = "ok"; current.removable = true; }
          return { kind: args?.kind, installed: true, already_installed: false, path: current?.path ?? "", bytes_downloaded: 0 };
        }
        case "runtime_setup_cancel": return true;
        case "runtime_setup_remove": {
          const current = runtimeSetup[args?.kind];
          if (current) { current.state = "not_installed"; current.installed = false; current.integrity = "not_installed"; current.removable = false; }
          return current ?? null;
        }
        case "plugin:event|listen": return 1;
        case "p8_video_overview": return video;
        case "p8_video_inputs": return [];
        case "p9_cad_overview": return cad;
        case "p9_cad_inputs": return [];
        case "local_models_scan":
        case "local_models_list": return localView(args?.kind);
        case "local_models_open": return localModelLocation(args?.kind);
        case "local_models_set_hidden": {
          let found = "image";
          for (const [kind, list] of Object.entries(localModels)) for (const item of list) if (item.id === args?.id) { item.hidden = Boolean(args?.hidden); found = kind; }
          return localModels[found] ?? [];
        }
        case "local_models_forget": {
          let result = [];
          for (const [kind, list] of Object.entries(localModels)) {
            const before = list.length;
            localModels[kind] = list.filter((item) => item.id !== args?.id);
            if (localModels[kind].length !== before) result = localModels[kind];
          }
          return result;
        }
        case "local_models_import_ollama": {
          const record = localModels.text.find((item) => item.id === args?.id);
          if (record) record.ollama_model = "uaw/my-qwen-demo:latest";
          return record ?? null;
        }
        case "storage_location_view": return storageLocation;
        case "storage_space_view": return { data_root: storageLocation.active_root, program_dir: storageLocation.program_dir, data_disk: { path: storageLocation.active_root, available_bytes: 200000000000, total_bytes: 512000000000 }, program_disk: { path: storageLocation.program_dir, available_bytes: 325000000000, total_bytes: 512000000000 }, checked_at_unix_ms: now };
        case "storage_location_set": {
          const root = args?.path ?? storageLocation.program_dir;
          storageLocation = { ...storageLocation, manual_root: args?.path ?? null, pending_root: root, source: args?.path ? "manual" : "portable", restart_required: root !== storageLocation.active_root, warning: null };
          return storageLocation;
        }
        case "storage_location_restart": return null;
        case "plugin:dialog|open": return dialogOpenResult;
        case "storage_migration_plan": {
          const target = args?.path ?? "D:/UAW2";
          return { source_root: storageLocation.active_root, target_root: target, possible: target !== storageLocation.active_root && target !== "D:/busy", reasons: target === "D:/busy" ? ["В выбранной папке уже есть файлы. Перенос возможен только в новую или пустую папку."] : [], entries: [{ name: "engines", is_dir: true, bytes: 24914475008, files: 166723, done: false, cleaned: false }], total_bytes: 43128247635, total_files: 166875, free_bytes: 200000000000, target_not_empty: false, target_has_data: false, ollama_source: "C:/Users/mock/.ollama/models", ollama_target: target + "/engine-data/ollama/models", ollama_bytes: 4683096738, ollama_files: 12, ollama_present: true, ollama_running: false, program_dir: storageLocation.program_dir, default_target: storageLocation.program_dir };
        }
        case "storage_migration_start": {
          const target = args?.path ?? "D:/UAW2";
          storageMigrationJournal = { schema: 1, direction: "move", phase: "awaiting_restart", source_root: storageLocation.active_root, target_root: target, previous_manual_root: storageLocation.manual_root, target_preexisted: false, created_at_unix_ms: now, updated_at_unix_ms: now, total_bytes: 43128247635, total_files: 166875, copied_bytes: 43128247635, copied_files: 166875, entries: [{ name: "engines", is_dir: true, bytes: 24914475008, files: 166723, done: true, cleaned: false }], ollama: { source: "C:/Users/mock/.ollama/models", target: target + "/engine-data/ollama/models", bytes: 4683096738, files: 12, state: "copied" }, error: null, cleanup_errors: [] };
          storageLocation = { ...storageLocation, manual_root: target, pending_root: target, source: "manual", restart_required: target !== storageLocation.active_root, warning: null };
          return storageMigrationJournal;
        }
        case "storage_migration_status": return storageMigrationJournal;
        case "storage_migration_rollback": {
          const target = storageMigrationJournal ? storageMigrationJournal.source_root : "D:/UAW";
          const from = storageMigrationJournal ? storageMigrationJournal.target_root : "D:/UAW2";
          storageMigrationJournal = { ...storageMigrationJournal, direction: "rollback", phase: "rollback_awaiting_restart", source_root: from, target_root: target };
          storageLocation = { ...storageLocation, manual_root: null, pending_root: target, source: "portable", restart_required: target !== storageLocation.active_root, warning: null };
          return storageMigrationJournal;
        }
        case "storage_migration_cleanup": return storageMigrationJournal;
        case "storage_migration_ollama": return storageMigrationJournal;
        case "storage_migration_dismiss": storageMigrationJournal = null; return null;
        case "storage_inventory_scan": storageInventory = storageCleanupDone ? { ...mockStorageInventory(), candidates: [], candidates_bytes: 0, duplicates: [], duplicates_wasted_bytes: 0 } : mockStorageInventory(); return storageInventory;
        case "storage_inventory_clean": {
          const ids = Array.isArray(args?.ids) ? args.ids : [];
          storageCleanupDone = true;
          storageInventory = { ...mockStorageInventory(), candidates: mockStorageInventory().candidates.filter((item) => !ids.includes(item.id)) };
          return { removed: ids, failed: [], freed_bytes: 6291456, freed_files: 13 };
        }
        default: return [];
      }
    },
  };
})();
`;

const server = staticServer();
await new Promise((resolveListen) => server.listen(0, "127.0.0.1", resolveListen));
const pagePort = server.address().port;
const debugPort = await freePort();
const profileDir = join(tmpdir(), "uaw-ui-g-" + process.pid + "-" + Date.now());
await mkdir(profileDir, { recursive: true });
const browser = spawn(browserPath, [
  "--headless=new",
  "--disable-gpu",
  "--no-first-run",
  "--no-default-browser-check",
  "--disable-extensions",
  "--autoplay-policy=no-user-gesture-required",
  "--remote-debugging-port=" + debugPort,
  "--user-data-dir=" + profileDir,
  "--window-size=1366,768",
  "about:blank",
], { stdio: "ignore", windowsHide: true });

let cdp;
const errors = [];
const failures = [];
const check = (condition, message) => {
  if (!condition) failures.push(message);
};

try {
  let targets;
  for (let attempt = 0; attempt < 80; attempt += 1) {
    try {
      targets = await (await fetch("http://127.0.0.1:" + debugPort + "/json")).json();
      if (targets.some((target) => target.type === "page")) break;
    } catch {}
    await delay(100);
  }
  const target = targets?.find((item) => item.type === "page");
  if (!target) throw new Error("Chromium page target was not created.");
  cdp = new Cdp(target.webSocketDebuggerUrl);
  await Promise.all([cdp.send("Page.enable"), cdp.send("Runtime.enable"), cdp.send("Log.enable"), cdp.send("Network.enable")]);
  cdp.on("Runtime.exceptionThrown", (event) => errors.push(event.exceptionDetails?.exception?.description ?? event.exceptionDetails?.text ?? "Runtime exception"));
  cdp.on("Runtime.consoleAPICalled", (event) => {
    if (event.type === "error") errors.push(event.args?.map((arg) => arg.value ?? arg.description ?? "").join(" "));
    if (event.type === "assert") errors.push("console.assert failed");
  });
  cdp.on("Log.entryAdded", (event) => {
    if (event.entry?.level === "error") errors.push(event.entry.text);
  });
  await cdp.send("Page.addScriptToEvaluateOnNewDocument", { source: mockSource });

  const evaluate = async (expression) => {
    const result = await cdp.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text);
    return result.result?.value;
  };
  const waitFor = async (expression, timeout = 8000) => {
    const started = Date.now();
    while (Date.now() - started < timeout) {
      if (await evaluate(expression)) return;
      await delay(80);
    }
    throw new Error("Timed out waiting for: " + expression + (errors.length ? " | console errors: " + JSON.stringify(errors.slice(0, 3)) : ""));
  };
  const viewport = async (width, height) => {
    await cdp.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    await delay(180);
  };
  const reload = async () => {
    await cdp.send("Page.navigate", { url: "http://127.0.0.1:" + pagePort + "/" });
    await waitFor("document.readyState === 'complete' && Boolean(document.querySelector('.app-shell'))");
    await waitFor("!document.querySelector('.splash-screen')", 9000);
    await delay(160);
  };
  const setStorage = async (values) => {
    await evaluate("(() => { const values = " + JSON.stringify(values) + "; for (const [key, value] of Object.entries(values)) localStorage.setItem(key, value); })()");
  };
  const capture = async (name) => {
    if (!screenshotDir) return;
    await mkdir(screenshotDir, { recursive: true });
    const image = await cdp.send("Page.captureScreenshot", { format: "png", captureBeyondViewport: false });
    await writeFile(join(screenshotDir, name + ".png"), Buffer.from(image.data, "base64"));
  };
  const inspectLayout = () => evaluate(`(() => {
    const visible = (el) => { const s = getComputedStyle(el); const r = el.getBoundingClientRect(); return s.display !== "none" && s.visibility !== "hidden" && r.width > 1 && r.height > 1; };
    const selectors = ".topbar,.sidebar,.page-scroll,.chat-surface,.composer-pill,.composer-controls > *,.top-actions button,.queue-popover,.response-style-popover,.ui-select-menu";
    const overflow = [...document.querySelectorAll(selectors)].filter(visible).filter((el) => {
      const r = el.getBoundingClientRect();
      return r.left < -1 || r.right > innerWidth + 1 || r.top < -1 || r.bottom > innerHeight + 1;
    }).map((el) => ({ className: String(el.className), tag: el.tagName, rect: (() => { const r = el.getBoundingClientRect(); return [Math.round(r.left), Math.round(r.top), Math.round(r.right), Math.round(r.bottom)]; })() }));
    const clipped = [...document.querySelectorAll(".top-actions button,.sidebar-nav button,.sidebar-foot-btn,.composer-controls button,.composer-controls .ui-select-trigger > span:first-child")].filter(visible).filter((el) => el.scrollWidth > el.clientWidth + 2 && !["hidden", "clip"].includes(getComputedStyle(el).overflowX)).map((el) => ({ text: el.textContent?.trim().slice(0, 50), scrollWidth: el.scrollWidth, clientWidth: el.clientWidth }));
    const sidebar = document.querySelector(".sidebar");
    const sidebarOverflowX = sidebar ? sidebar.scrollWidth - sidebar.clientWidth : 0;
    return { viewport: [innerWidth, innerHeight], documentWidth: document.documentElement.scrollWidth, bodyWidth: document.body.scrollWidth, overflow, clipped, sidebarOverflowX, dir: document.documentElement.dir, lang: document.documentElement.lang };
  })()`);

  const inspectWorkshop = () => evaluate(`(() => {
    const root = document.querySelector('.workshop');
    if (!root) return { missing: true };
    const visible = (el) => { const s = getComputedStyle(el); const r = el.getBoundingClientRect(); return s.display !== 'none' && s.visibility !== 'hidden' && r.width > 1 && r.height > 1; };
    const overflow = [...root.querySelectorAll('*')].filter(visible).filter((el) => { const r = el.getBoundingClientRect(); return r.left < -1 || r.right > innerWidth + 1; }).map((el) => { const r = el.getBoundingClientRect(); return { className: String(el.className).slice(0, 80), tag: el.tagName, rect: [Math.round(r.left), Math.round(r.top), Math.round(r.right), Math.round(r.bottom)] }; });
    const frame = root.querySelector('.workshop-frame');
    const r = frame ? frame.getBoundingClientRect() : null;
    return { documentWidth: Math.max(document.documentElement.scrollWidth, document.body.scrollWidth), overflow, frameRight: r ? Math.round(r.right) : null, viewport: innerWidth };
  })()`);

  await viewport(1366, 768);
  await reload();
  check(await evaluate("Boolean(document.querySelector('.chat-surface .composer-pill .composer-controls .composer-mode'))") , "Chat view is not rendered with the unified composer pill.");
  check(await evaluate("document.querySelectorAll('.composer-pill').length === 1 && Boolean(document.querySelector('.composer-pill textarea')) && Boolean(document.querySelector('.composer-pill .composer-model')) && Boolean(document.querySelector('.composer-pill .response-style')) && Boolean(document.querySelector('.composer-pill .attach-button'))"), "The composer does not contain message, model, mode, style and attachment controls in one pill.");
  check(await evaluate("getComputedStyle(document.querySelector('.sidebar')).backdropFilter !== 'none'"), "Transparent islands are enabled, but the sidebar has no backdrop blur.");
  check(await evaluate("getComputedStyle(document.querySelector('.composer-pill')).position === 'relative'"), "Composer pill is not positioned for anchored popovers.");
  const baseLayout = await inspectLayout();
  check(baseLayout.documentWidth <= baseLayout.viewport[0] && baseLayout.overflow.length === 0 && baseLayout.sidebarOverflowX <= 1, "Base 1366x768 layout overflows: " + JSON.stringify(baseLayout));
  await capture("ui-g-1366-dark");

  await evaluate("document.querySelector('.conversation-settings summary')?.click()");
  await waitFor("Boolean(document.querySelector('.conversation-settings select'))");
  check(await evaluate("(() => { const root = document.querySelector('.conversation-settings'); return root.querySelectorAll('select option').length === 7 && root.textContent.includes('Занято по оценке') && root.textContent.includes('резерв') && root.textContent.includes('токенов на ответ') && Boolean(root.querySelector('.context-meter')); })()"), "Managed context did not show fixed choices, estimated usage and reply reserve.");
  await evaluate("document.querySelector('.conversation-settings summary')?.click()");
  await evaluate("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'B', ctrlKey: true, shiftKey: true, bubbles: true }))");
  await waitFor("document.querySelector('.app-shell')?.classList.contains('sidebar-mode-compact')");
  check(await evaluate("(() => { const bar = document.querySelector('.sidebar'); const nav = bar.querySelector('.sidebar-nav button'); return Math.round(bar.getBoundingClientRect().width) === 68 && getComputedStyle(nav.querySelector('.nav-text')).display === 'none' && nav.getAttribute('aria-label')?.length > 0 && nav.title.length > 0; })()"), "Compact sidebar did not collapse to icons with accessible names and tooltips.");
  await evaluate("document.querySelector('.sidebar-nav button')?.focus()");
  await delay(250);
  check(await evaluate("document.querySelector('.sidebar').getBoundingClientRect().width > 200"), "Compact sidebar did not expand on keyboard focus.");
  await evaluate("document.activeElement?.blur()");
  await delay(250);
  await capture("ui-g-sidebar-compact");
  await evaluate("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'B', ctrlKey: true, shiftKey: true, bubbles: true }))");
  await waitFor("document.querySelector('.app-shell')?.classList.contains('sidebar-mode-hidden')");
  check(await evaluate("Boolean(document.querySelector('.sidebar-restore')) && Math.round(document.querySelector('.workspace').getBoundingClientRect().left) <= 30"), "Hidden sidebar did not free the full content width or expose restore action.");
  await reload();
  await waitFor("document.querySelector('.app-shell')?.classList.contains('sidebar-mode-hidden')");
  await evaluate("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'B', ctrlKey: true, shiftKey: true, bubbles: true }))");
  await waitFor("document.querySelector('.app-shell')?.classList.contains('sidebar-mode-expanded')");

  await evaluate("(() => { const button = document.querySelector('.help-toggle'); button.focus(); button.click(); })()");
  await waitFor("Boolean(document.querySelector('[role=dialog].help-modal'))");
  check(await evaluate("document.querySelectorAll('.help-limits li').length === 6"), "Help dialog does not list all accepted release limits.");
  await waitFor("Boolean(document.querySelector('.help-modal')?.contains(document.activeElement))", 2000).catch(() => undefined);
  check(await evaluate("Boolean(document.querySelector('.help-modal')?.contains(document.activeElement))"), "Help dialog did not receive focus.");
  await evaluate("document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
  await waitFor("!document.querySelector('[role=dialog].help-modal')");
  await waitFor("Boolean(document.activeElement?.classList.contains('help-toggle'))", 2000).catch(() => undefined);
  check(await evaluate("document.activeElement?.classList.contains('help-toggle')"), "Focus did not return to Help after Escape.");

  await evaluate("(() => { const t = document.querySelector('.composer-model .ui-select-trigger'); t.focus(); t.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true })); })()");
  await waitFor("Boolean(document.querySelector('.composer-model .ui-select-menu'))");
  const menuState = await evaluate("(() => { const root = document.querySelector('.composer-model'); const menu = root.querySelector('.ui-select-menu'); const r = menu.getBoundingClientRect(); return { placement: root.dataset.placement, inside: r.top >= 0 && r.bottom <= innerHeight, animation: getComputedStyle(menu).animationName }; })()");
  check(menuState.placement === "top" && menuState.inside, "Composer model list does not open upward inside the viewport: " + JSON.stringify(menuState));
  check(menuState.animation.includes("popover-in"), "Select list has no origin animation: " + JSON.stringify(menuState));
  await evaluate("document.querySelector('.composer-model .ui-select-trigger').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
  await waitFor("!document.querySelector('.composer-model .ui-select-menu')");
  check(await evaluate("document.activeElement === document.querySelector('.composer-model .ui-select-trigger')"), "Select did not restore focus after Escape.");

  await setStorage({ "uaw-advanced": "1", "uaw-high-contrast": "1", "uaw-reduce-transparency": "1", "uaw-calm-motion": "1" });
  await reload();
  check(await evaluate("document.documentElement.dataset.contrast === 'high' && document.documentElement.dataset.transparency === 'off' && document.documentElement.dataset.motion === 'reduced'"), "Saved accessibility preferences were not applied to the document.");
  check(await evaluate("getComputedStyle(document.querySelector('.topbar')).backdropFilter === 'none'"), "Opaque-islands preference still leaves backdrop blur enabled.");
  check(await evaluate("parseFloat(getComputedStyle(document.querySelector('.topbar button')).transitionDuration) < 0.02"), "Calm-motion preference still leaves long transitions enabled.");
  await evaluate("document.querySelector('.queue-trigger').click()");
  await waitFor("Boolean(document.querySelector('.queue-popover'))");
  const queueState = await evaluate("(() => { const el = document.querySelector('.queue-popover'); const r = el.getBoundingClientRect(); return { inside: r.left >= 0 && r.right <= innerWidth && r.top >= 0 && r.bottom <= innerHeight, animation: getComputedStyle(el).animationName, items: el.querySelectorAll('.queue-item').length }; })()");
  check(queueState.inside && queueState.items >= 2 && queueState.animation.includes("popover-in"), "Queue popover is outside the viewport or misses its origin animation: " + JSON.stringify(queueState));
  await capture("ui-g-queue-high-contrast");
  await evaluate("document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))");
  await waitFor("!document.querySelector('.queue-popover')");
  await waitFor("document.activeElement === document.querySelector('.queue-trigger')", 2000).catch(() => undefined);
  check(await evaluate("document.activeElement === document.querySelector('.queue-trigger')"), "Queue popover did not return focus after Escape.");

  await setStorage({ "uaw-high-contrast": "0", "uaw-reduce-transparency": "0", "uaw-calm-motion": "0", "uaw-theme": "dark", "uaw-locale": "ru", "uaw-advanced": "1" });
  await reload();
  for (const [width, height] of [[1418, 897], [700, 800], [640, 480], [1366, 768]]) {
    await viewport(width, height);
    const layout = await inspectLayout();
    check(layout.documentWidth <= width && layout.overflow.length === 0 && layout.clipped.length === 0 && layout.sidebarOverflowX <= 1, "Layout failed at " + width + "x" + height + ": " + JSON.stringify(layout));
  }

  const languages = ["ru", "en", "zh", "hi", "es", "fr", "ar", "pt", "bn", "ur"];
  for (const locale of languages) {
    await viewport(locale === "ar" ? 700 : 1366, locale === "ar" ? 800 : 768);
    await setStorage({ "uaw-locale": locale, "uaw-theme": locale === "ar" ? "light" : "dark", "uaw-advanced": "1", "uaw-high-contrast": "0", "uaw-reduce-transparency": "0", "uaw-calm-motion": "0" });
    await reload();
    const layout = await inspectLayout();
    check(layout.documentWidth <= layout.viewport[0] && layout.overflow.length === 0 && layout.clipped.length === 0 && layout.sidebarOverflowX <= 1, "Locale " + locale + " has an overflow or clipped control: " + JSON.stringify(layout));
    if (locale === "ar") {
      check(layout.dir === "rtl", "Arabic locale did not switch the document to RTL.");
      check(await evaluate("document.querySelector('.composer-pill')?.getBoundingClientRect().left >= 0"), "Arabic RTL layout moves the composer outside the viewport.");
      await capture("ui-g-700-light-ar-rtl");
    }
    if (locale === "ur") check(layout.dir === "rtl", "Urdu locale did not switch the document to RTL.");
  }

  await viewport(1366, 768);
  await setStorage({ "uaw-locale": "ru", "uaw-theme": "dark", "uaw-advanced": "1" });
  await reload();
  await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.includes('Управление ПК'))?.click()");
  await waitFor("Boolean(document.querySelector('.pc-control'))");
  const pcLayout = await inspectLayout();
  check(pcLayout.documentWidth <= 1366 && pcLayout.overflow.length === 0 && pcLayout.clipped.length === 0, "P6 control screen overflows: " + JSON.stringify(pcLayout));
  await evaluate("Array.from(document.querySelectorAll('.pc-control button')).find((button) => button.textContent?.trim() === 'Наблюдать')?.click()");
  await waitFor("Boolean(document.querySelector('.pc-elements button'))", 5000);
  await evaluate("Array.from(document.querySelectorAll('.pc-control button')).find((button) => button.textContent?.trim() === 'Запросить подтверждение')?.click()");
  await waitFor("Boolean(document.querySelector('.confirm-box'))", 5000);
  await evaluate("document.querySelector('.confirm-box .primary')?.click()");
  await waitFor("Boolean(document.querySelector('.pc-result.completed'))", 5000);
  check(await evaluate("document.querySelector('.pc-result.completed')?.textContent?.includes('Действие выполнено и проверено')"), "P6 confirmation flow did not show a verified result.");
  await capture("ui-g-p6-control");

  await viewport(1366, 768);
  await setStorage({ "uaw-locale": "ru", "uaw-theme": "dark", "uaw-advanced": "1" });
  await reload();
  await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.includes('Музыка и аудио'))?.click()");
  await waitFor("Boolean(document.querySelector('.music-studio'))");
  await waitFor("Boolean(document.querySelector('.music-studio .local-model-card'))");
  const musicLayout = await inspectLayout();
  check(musicLayout.documentWidth <= 1366 && musicLayout.overflow.length === 0 && musicLayout.clipped.length === 0, "P7 music screen overflows: " + JSON.stringify(musicLayout));
  check(await evaluate("document.querySelectorAll('.music-job').length === 1 && document.querySelector('.music-studio')?.textContent?.includes('ACE-Step 1.5') && document.querySelector('.music-studio')?.textContent?.includes('Только локально')"), "P7 music screen did not render engine and job status.");
  check(await evaluate("document.querySelector('.music-studio .local-models-panel')?.textContent?.includes('Свои веса ACE-Step') && document.querySelector('.music-studio .local-models-panel')?.textContent?.includes('ACE-Step 1.5 turbo — свои веса') && document.querySelector('.music-studio .local-models-panel')?.textContent?.includes('Расположение моделей')"), "P7 music screen did not render the own weights panel.");
  await capture("ui-g-p7-music");

  await viewport(1366, 768);
  await setStorage({ "uaw-locale": "ru", "uaw-theme": "dark", "uaw-advanced": "1" });
  await reload();
  await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.trim() === 'Видео')?.click()");
  await waitFor("Boolean(document.querySelector('.video-studio .music-job'))");
  await waitFor("Boolean(document.querySelector('.video-studio .local-model-card'))");
  const videoLayout = await inspectLayout();
  check(videoLayout.documentWidth <= 1366 && videoLayout.overflow.length === 0 && videoLayout.clipped.length === 0, "P8 video screen overflows: " + JSON.stringify(videoLayout));
  check(await evaluate("document.querySelectorAll('.video-studio .music-job').length === 1 && document.querySelector('.video-studio')?.textContent?.includes('Wan2.2 TI2V-5B') && document.querySelector('.video-studio')?.textContent?.includes('Только локально') && document.querySelector('.video-studio')?.textContent?.includes('export.mp4')"), "P8 video screen did not render model, engine and verified export.");
  check(await evaluate("document.querySelector('.video-studio .local-models-panel')?.textContent?.includes('Wan2.2 TI2V-5B — свои файлы') && document.querySelector('.video-studio .local-models-panel')?.textContent?.includes('своя') && document.querySelector('.video-studio .local-models-panel')?.textContent?.includes('Расположение моделей')"), "P8 video screen did not render the own Wan2.2 files panel.");
  await capture("ui-g-p8-video");

  await viewport(1366, 768);
  await setStorage({ "uaw-locale": "ru", "uaw-theme": "dark", "uaw-advanced": "1" });
  await reload();
  await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.trim() === '3D и CAD')?.click()");
  await waitFor("Boolean(document.querySelector('.cad-studio .music-jobs .music-job'))");
  await waitFor("Boolean(document.querySelector('.cad-studio .local-model-card'))");
  const cadLayout = await inspectLayout();
  check(cadLayout.documentWidth <= 1366 && cadLayout.overflow.length === 0 && cadLayout.clipped.length === 0, "P9 CAD screen overflows: " + JSON.stringify(cadLayout));
  check(await evaluate("document.querySelectorAll('.cad-studio .music-jobs .music-job').length === 3 && document.querySelectorAll('.cad-studio .settings-grid input[type=number]').length === 6 && document.querySelector('.cad-studio')?.textContent?.includes('CadQuery 2.8.0') && document.querySelector('.cad-studio')?.textContent?.includes('mounting_plate.step') && document.querySelector('.cad-studio')?.textContent?.includes('Водонепроницаемая сетка')"), "P9 CAD screen did not render engines, template fields, outputs and validation.");
  check(await evaluate("document.querySelector('.cad-studio .local-models-panel')?.textContent?.includes('bracket.stl') && document.querySelector('.cad-studio .local-models-panel')?.textContent?.includes('Расположение моделей')"), "P9 CAD screen did not render the own source models panel.");
  await capture("ui-g-p9-cad");

  await viewport(1366, 768);
  await setStorage({ "uaw-locale": "ru", "uaw-theme": "dark", "uaw-advanced": "1" });
  await reload();
  await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.includes('Музыка и аудио'))?.click()");
  await waitFor("Boolean(document.querySelector('.music-studio .runtime-setup'))");
  await waitFor("Boolean(document.querySelector('.music-studio .runtime-setup')?.textContent?.includes('Установлено'))");
  check(await evaluate("(() => { const panel = document.querySelector('.music-studio .runtime-setup'); const text = panel?.textContent ?? ''; return text.includes('ACE-Step 1.5 — локальная музыка') && text.includes('Установлено') && text.includes('готово 25 из 25') && !text.includes('pwsh') && !text.includes('prepare-cadquery-runtime'); })()"), "P7 music screen did not render the ACE-Step runtime setup controls without terminal hints.");
  const rangeSetupLayout = await inspectLayout();
  check(rangeSetupLayout.documentWidth <= 1366 && rangeSetupLayout.overflow.length === 0 && rangeSetupLayout.clipped.length === 0, "Music runtime setup controls overflow: " + JSON.stringify(rangeSetupLayout));
  await evaluate("Object.assign(window.__UAW_MOCK_RUNTIME__.acestep, { state: 'partial', installed: false, integrity: 'partial', ready_files: 9 }); Array.from(document.querySelectorAll('.music-studio .runtime-setup button')).find((button) => button.textContent?.includes('Обновить статус'))?.click();");
  await waitFor("Array.from(document.querySelectorAll('.music-studio .runtime-setup button')).some((button) => button.textContent?.includes('Продолжить установку'))", 5000);
  check(await evaluate("(() => { const panel = document.querySelector('.music-studio .runtime-setup'); return panel?.textContent?.includes('Не полностью') && panel?.textContent?.includes('готово 9 из 25') && Array.from(panel?.querySelectorAll('button') ?? []).some((button) => button.textContent?.includes('Продолжить установку')); })()"), "Runtime setup partial state did not show the incomplete badge, file count and continue action.");
  await evaluate("Array.from(document.querySelectorAll('.music-studio .runtime-setup button')).find((button) => button.textContent?.includes('Продолжить установку'))?.click()");
  await waitFor("Boolean(document.querySelector('.music-studio .runtime-setup')?.textContent?.includes('Установлено'))", 5000);
  check(await evaluate("window.__UAW_MOCK_RUNTIME__.acestep.installed === true && document.querySelector('.music-studio .runtime-setup')?.textContent?.includes('Установка завершена')"), "Runtime setup install button did not run the install command and report completion.");
  await capture("ui-g-runtime-setup");

  await viewport(1366, 768);
  await setStorage({ "uaw-locale": "ru", "uaw-theme": "dark", "uaw-advanced": "1" });
  await reload();
  await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.trim() === '3D и CAD')?.click()");
  await waitFor("Boolean(document.querySelector('.cad-studio .runtime-setup'))");
  await waitFor("Boolean(document.querySelector('.cad-studio .runtime-setup')?.textContent?.includes('Установлено'))");
  check(await evaluate("(() => { const text = Array.from(document.querySelectorAll('.cad-studio .runtime-setup')).map((node) => node.textContent ?? '').join(' '); return text.includes('CadQuery 2.8.0 и trimesh 5.2.6') && text.includes('Установлено') && !text.includes('pwsh') && !text.includes('prepare-cadquery-runtime'); })()"), "P9 CAD screen did not render the CadQuery runtime setup controls without terminal hints.");

  await viewport(1366, 768);
  await setStorage({ "uaw-locale": "ru", "uaw-theme": "dark", "uaw-advanced": "1" });
  await reload();
  await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.includes('Подключение и модели'))?.click()");
  await waitFor("Boolean(document.querySelector('.local-models-panel .local-model-card'))");
  check(await evaluate("document.querySelector('.local-models-panel')?.textContent?.includes('Свои текстовые модели GGUF') && document.querySelector('.local-models-panel')?.textContent?.includes('my-qwen') && document.querySelector('.local-models-panel')?.textContent?.includes('Подключить в Ollama')"), "Text models screen did not render the own GGUF panel and import action.");
  await evaluate("Array.from(document.querySelectorAll('.local-model-card button')).find((button) => button.textContent?.includes('Подключить в Ollama'))?.click()");
  await waitFor("document.querySelector('.local-models-panel')?.textContent?.includes('подключена в Ollama')", 5000);
  check(await evaluate("document.querySelector('.local-model-card')?.textContent?.includes('подключена в Ollama')"), "Own GGUF did not show the connected state after Ollama import.");
  await capture("ui-g-local-text-models");

    const today = new Date();
    const expectedWinter = today.getMonth() === 11 || today.getMonth() === 0 || (today.getMonth() === 1 && today.getDate() === 1);

    await viewport(1366, 768);
    await setStorage({ "uaw-locale": "ru", "uaw-theme": "dark", "uaw-advanced": "0", "uaw-high-contrast": "0", "uaw-reduce-transparency": "0", "uaw-calm-motion": "0" });
    await reload();
    await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.trim() === 'Мастерская')?.click()");
    await waitFor("Boolean(document.querySelector('.workshop .image-workshop-tool'))");
    await waitFor("Boolean(document.querySelector('.image-preview'))", 5000);
    await waitFor("Boolean(document.querySelector('.image-workshop-tool .local-model-card'))");
    check(await evaluate("document.querySelectorAll('.workshop-tabs [role=tab]').length === 4 && Boolean(document.querySelector('#image-workshop-prompt')) && document.querySelectorAll('.workshop-settings-grid label').length === 4 && Boolean(document.querySelector('.image-workshop-tool .workshop-generate-button'))"), "Workshop image screen is missing tool tabs, prompt, settings or generate button.");
    check(await evaluate("document.querySelectorAll('.workshop-right-tabs [role=tab]').length === 2 && Boolean(document.querySelector('.image-preview')) && document.querySelector('.image-workshop-result')?.textContent?.includes('Зимний домик у озера')"), "Workshop image result does not show preview, metadata and result/history tabs.");
    check(await evaluate("document.querySelector('.image-workshop-tool .local-models-panel')?.textContent?.includes('Свои модели изображений') && document.querySelector('.image-workshop-tool .local-models-panel')?.textContent?.includes('my-style') && document.querySelector('.image-workshop-tool .local-models-panel')?.textContent?.includes('Расположение моделей')"), "Workshop image screen did not render the own image models panel.");
    const seasonState = await evaluate("({ season: document.documentElement.dataset.season, garland: Boolean(document.querySelector('.winter-garland')), bulbs: document.querySelectorAll('.winter-garland span').length, snow: Boolean(document.querySelector('.workshop-snow')) })");
    check(seasonState.season === (expectedWinter ? "winter" : "none") && seasonState.garland === expectedWinter && seasonState.bulbs === (expectedWinter ? 18 : 0) && seasonState.snow === expectedWinter, "Winter theme state does not match the system date: " + JSON.stringify(seasonState));
    const workshopLayout = await inspectWorkshop();
    check(workshopLayout.documentWidth <= 1366 && workshopLayout.overflow.length === 0 && workshopLayout.frameRight <= 1366, "Workshop image screen overflows at 1366x768: " + JSON.stringify(workshopLayout));
    await capture("ui-g-workshop-image");

    await evaluate("Array.from(document.querySelectorAll('.workshop-right-tabs [role=tab]')).find((button) => button.textContent?.includes('История'))?.click()");
    await waitFor("document.querySelectorAll('.workshop-history-item').length >= 2");
    check(await evaluate("document.querySelectorAll('.workshop-history-item').length === 2 && document.querySelector('.workshop-history-item')?.textContent?.includes('Открыть результат')"), "Workshop image history does not list completed and running jobs.");
    await evaluate("document.querySelector('.workshop-history-item .secondary')?.click()");
    await waitFor("Boolean(document.querySelector('.image-preview'))");

    await viewport(640, 480);
    const smallWorkshopLayout = await inspectWorkshop();
    check(smallWorkshopLayout.documentWidth <= 640 && smallWorkshopLayout.overflow.length === 0, "Workshop image screen overflows at 640x480: " + JSON.stringify(smallWorkshopLayout));
    await viewport(1366, 768);

    await evaluate("Array.from(document.querySelectorAll('.workshop-tabs [role=tab]')).find((button) => button.textContent?.includes('Видео'))?.click()");
    await waitFor("Boolean(document.querySelector('.workshop .video-studio.workshop-embed .music-job'))");
    check(await evaluate("Boolean(document.querySelector('.workshop .video-studio.workshop-embed .video-compose-panel textarea')) && Boolean(document.querySelector('.workshop .video-studio.workshop-embed .music-grid + .video-compose-panel'))"), "Workshop video tool is missing prompt and settings panels.");
    const videoWorkshopLayout = await inspectWorkshop();
    check(videoWorkshopLayout.documentWidth <= 1366 && videoWorkshopLayout.overflow.length === 0, "Workshop video screen overflows: " + JSON.stringify(videoWorkshopLayout));

    await evaluate("Array.from(document.querySelectorAll('.workshop-tabs [role=tab]')).find((button) => button.textContent?.includes('Звук'))?.click()");
    await waitFor("Boolean(document.querySelector('.workshop .music-studio.workshop-embed.instrumental-only'))");
    check(await evaluate("!document.querySelector('.instrumental-only #music-lyrics') && document.querySelector('.instrumental-only')?.textContent?.includes('Создать звуковую сцену') && document.querySelector('.instrumental-only')?.textContent?.includes('ACE-Step')"), "Workshop sound tool did not render the instrumental-only workflow.");
    const soundWorkshopLayout = await inspectWorkshop();
    check(soundWorkshopLayout.documentWidth <= 1366 && soundWorkshopLayout.overflow.length === 0, "Workshop sound screen overflows: " + JSON.stringify(soundWorkshopLayout));

    await evaluate("Array.from(document.querySelectorAll('.workshop-tabs [role=tab]')).find((button) => button.textContent?.includes('Музыка'))?.click()");
    await waitFor("Boolean(document.querySelector('.workshop .music-studio.workshop-embed:not(.instrumental-only) #music-lyrics'))");
    check(await evaluate("document.querySelectorAll('.lyrics-actions button').length === 2 && document.querySelector('.lyrics-actions')?.textContent?.includes('Написать текст') && document.querySelector('.lyrics-actions')?.textContent?.includes('Улучшить текст')"), "Workshop music tool is missing lyric generation controls.");
    await evaluate("(() => { const ta = document.querySelector('.workshop .music-compose-panel textarea'); const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set; set.call(ta, 'Тихая зимняя песня о возвращении домой'); ta.dispatchEvent(new Event('input', { bubbles: true })); return true; })()");
    await waitFor("Boolean(Array.from(document.querySelectorAll('.lyrics-actions button')).find((button) => button.textContent?.includes('Написать текст') && !button.disabled))");
    await evaluate("Array.from(document.querySelectorAll('.lyrics-actions button')).find((button) => button.textContent?.includes('Написать текст'))?.click()");
    await waitFor("document.querySelector('#music-lyrics')?.value?.includes('Снег ложится на окно')", 5000);
    check(await evaluate("document.querySelector('.workshop .music-studio .notice')?.textContent?.includes('Текст готов: Ollama Local')"), "Lyric generation did not report the provider and fill the lyrics field.");
    const musicWorkshopLayout = await inspectWorkshop();
    check(musicWorkshopLayout.documentWidth <= 1366 && musicWorkshopLayout.overflow.length === 0, "Workshop music screen overflows: " + JSON.stringify(musicWorkshopLayout));
    await capture("ui-g-workshop-music");

  await viewport(1366, 768);
  await setStorage({ "uaw-locale": "ru", "uaw-theme": "light", "uaw-advanced": "0" });
  await reload();
  await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.includes('Настройки'))?.click()");
  await waitFor("Boolean(document.querySelector('.appearance-panel'))");
  await waitFor("Boolean(document.querySelector('.storage-location-panel .storage-facts'))");
  check(await evaluate("document.querySelector('.storage-location-panel [data-storage=active-root]')?.textContent === 'D:/UAW' && document.querySelector('.storage-location-panel')?.textContent?.includes('Папка программы') && !document.querySelector('.storage-location-panel')?.textContent?.includes('Перезапустить UAW')"), "Storage location panel did not show the portable default without a restart prompt.");
  await waitFor("Boolean(document.querySelector('.storage-location-panel .storage-space'))");
  check(await evaluate("(() => { const text = document.querySelector('.storage-location-panel .storage-space')?.textContent ?? ''; return text.includes('Свободно на диске') && text.includes('ГБ'); })()"), "Storage location panel did not show free disk space.");
  await evaluate("document.querySelector('.diagnostic-settings-panel button.primary')?.click()");
  await waitFor("Boolean(document.querySelector('.system-check-result'))");
  check(await evaluate("(() => { const result = document.querySelector('.system-check-result'); const text = result?.textContent ?? ''; return result?.classList.contains('status-blocked') && text.includes('Windows') && text.includes('Видеодрайвер') && text.includes('Оперативная память') && text.includes('Свободное место') && text.includes('FFmpeg') && result?.querySelectorAll('.system-check-item').length === 5 && Boolean(result?.querySelector('.system-check-blockers')); })()"), "One-click system check did not show hardware, free space, engines and blockers.");
  const appearanceLayout = await inspectLayout();
  check(appearanceLayout.documentWidth <= 1366 && appearanceLayout.overflow.length === 0 && appearanceLayout.sidebarOverflowX <= 1, "Appearance settings panel overflows: " + JSON.stringify(appearanceLayout));
  await capture("ui-g-settings-light");

  // Этап 2: перенос данных и наведение порядка.
  await evaluate("Array.from(document.querySelectorAll('.storage-location-panel button')).find((button) => button.textContent?.includes('Выбрать папку'))?.click()");
  await waitFor("Boolean(document.querySelector('.storage-plan'))");
  check(await evaluate("document.querySelector('.storage-plan')?.textContent?.includes('D:/UAW-moved') && Boolean(document.querySelector('.storage-plan button.primary')) && document.querySelector('.storage-plan')?.textContent?.includes('Переключить без переноса') && document.querySelector('.storage-plan')?.textContent?.includes('Перенести данные')"), "Storage migration plan dialog did not show the target folder and actions.");
  const storagePlanLayout = await inspectLayout();
  check(storagePlanLayout.documentWidth <= 1366 && storagePlanLayout.overflow.length === 0, "Storage migration plan overflows: " + JSON.stringify(storagePlanLayout));
  await evaluate("document.querySelector('.storage-plan button.primary')?.click()");
  await waitFor("Boolean(document.querySelector('.storage-journal[data-migration-phase=awaiting_restart]'))");
  check(await evaluate("document.querySelector('.storage-journal')?.textContent?.includes('D:/UAW-moved') && document.querySelector('.storage-location-panel')?.textContent?.includes('Перезапустить UAW')"), "Storage migration result did not request a restart.");
  const storageJournalLayout = await inspectLayout();
  check(storageJournalLayout.documentWidth <= 1366 && storageJournalLayout.overflow.length === 0, "Storage migration journal overflows: " + JSON.stringify(storageJournalLayout));
  await capture("ui-g-storage-migration");
  await evaluate("Array.from(document.querySelectorAll('.storage-cleanup-panel button')).find((button) => button.textContent?.includes('Проверить лишние файлы'))?.click()");
  await waitFor("Boolean(document.querySelector('.storage-cleanup-panel .cleanup-list'))");
  check(await evaluate("document.querySelectorAll('.storage-cleanup-panel .cleanup-item').length === 2 && document.querySelector('.storage-cleanup-panel')?.textContent?.includes('Дубликаты') && document.querySelector('.storage-cleanup-panel')?.textContent?.includes('OllamaSetup.exe')"), "Storage cleanup inventory did not list leftovers and duplicates.");
  await evaluate("Array.from(document.querySelectorAll('.storage-cleanup-panel button')).find((button) => button.textContent?.includes('Удалить выбранное'))?.click()");
  await waitFor("Boolean(document.querySelector('.cleanup-confirm'))");
  check(await evaluate("document.querySelector('.cleanup-confirm')?.textContent?.includes('Удалить выбранные файлы')"), "Cleanup confirmation did not appear.");
  await evaluate("document.querySelector('.cleanup-confirm button.primary')?.click()");
  await waitFor("Boolean(document.querySelector('.storage-cleanup-panel [role=status]'))");
  check(await evaluate("document.querySelector('.storage-cleanup-panel [role=status]')?.textContent?.includes('Удалено') && document.querySelector('.storage-cleanup-panel')?.textContent?.includes('Лишних файлов не найдено')"), "Cleanup report did not show the removal result: " + await evaluate("document.querySelector('.storage-cleanup-panel')?.textContent"));
  const cleanupLayout = await inspectLayout();
  check(cleanupLayout.documentWidth <= 1366 && cleanupLayout.overflow.length === 0, "Storage cleanup panel overflows: " + JSON.stringify(cleanupLayout));
  await capture("ui-g-storage-cleanup");

  await reload();
  await evaluate("window.__UAW_MOCK_STORAGE__.setLocation({ active_root: 'D:/UAW-moved', program_dir: 'D:/UAW', settings_file: 'D:/UAW/config/uaw.json', manual_root: 'D:/UAW-moved', pending_root: 'D:/UAW-moved', source: 'manual', legacy_root: null, restart_required: false, warning: null }); window.__UAW_MOCK_STORAGE__.setJournal({ schema: 1, direction: 'move', phase: 'completed', source_root: 'D:/UAW', target_root: 'D:/UAW-moved', previous_manual_root: null, target_preexisted: false, created_at_unix_ms: Date.now(), updated_at_unix_ms: Date.now(), total_bytes: 1000, total_files: 2, copied_bytes: 1000, copied_files: 2, entries: [{ name: 'engines', is_dir: true, bytes: 1000, files: 2, done: true, cleaned: true }], ollama: { source: 'C:/Users/mock/.ollama/models', target: 'D:/UAW-moved/engine-data/ollama/models', bytes: 10, files: 1, state: 'skipped_running' }, error: null, cleanup_errors: [] });");
  await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.includes('Настройки'))?.click()");
  await waitFor("Boolean(document.querySelector('.storage-journal[data-migration-phase=completed]'))");
  check(await evaluate("document.querySelector('.storage-journal')?.textContent?.includes('Старая папка очищена') && Boolean(document.querySelector('.storage-journal')?.textContent?.includes('Перенести модели Ollama')) && Boolean(Array.from(document.querySelectorAll('.storage-journal button')).find((button) => button.textContent?.includes('Вернуть данные в прежнюю папку')))"), "Completed storage migration journal did not show cleanup, rollback and Ollama retry actions.");
  await waitFor("Boolean(document.querySelector('.storage-location-panel .storage-space'))");
  check(await evaluate("(() => { const text = document.querySelector('.storage-location-panel .storage-space')?.textContent ?? ''; return text.includes('Свободно на диске данных') && text.includes('Свободно на диске программы') && text.includes('186,3') && text.includes('302,7'); })()"), "Storage location panel did not show free space for both the data and program disks.");
  await evaluate("Array.from(document.querySelectorAll('.storage-journal button')).find((button) => button.textContent?.includes('Вернуть данные в прежнюю папку'))?.click()");
  await waitFor("Boolean(document.querySelector('.storage-rollback-confirm'))");
  check(await evaluate("document.querySelector('.storage-rollback-confirm')?.textContent?.includes('D:/UAW')"), "Rollback confirmation did not mention the previous folder.");
  await evaluate("document.querySelector('.storage-rollback-confirm button.primary')?.click()");
  await waitFor("Boolean(document.querySelector('.storage-journal[data-migration-phase=rollback_awaiting_restart]'))");
  check(await evaluate("document.querySelector('.storage-journal')?.textContent?.includes('Данные возвращены')"), "Storage rollback did not report the return to the previous folder.");

  await setStorage({ "uaw-advanced": "1" });
  await reload();
  await evaluate("Array.from(document.querySelectorAll('.sidebar-nav button')).find((button) => button.textContent?.includes('Настройки'))?.click()");
  await waitFor("Boolean(document.querySelector('.update-panel .app-update-group'))");
  check(await evaluate("Boolean(document.querySelector('.update-panel')?.textContent?.includes('Установленная версия: 1.1.0')) && Boolean(document.querySelector('.update-panel')?.textContent?.includes('Открытая бета')) && Boolean(document.querySelector('.update-panel')?.textContent?.includes('Проверка ещё не выполнялась'))"), "P10 app update panel did not show the current version, open-beta label and idle state.");
  await evaluate("Array.from(document.querySelectorAll('.app-update-group button')).find((button) => button.textContent?.includes('Проверить приложение'))?.click()");
  await waitFor("Boolean(document.querySelector('.app-update-available'))");
  check(await evaluate("document.querySelector('.app-update-available')?.textContent?.includes('Доступна версия 1.0.3') && document.querySelector('.app-update-available')?.textContent?.includes('Подписанное обновление') && Boolean(Array.from(document.querySelectorAll('.app-update-available button')).find((button) => button.textContent?.includes('Скачать и установить')))"), "P10 app update panel did not render the available release, notes and install action.");
  const appUpdateLayout = await inspectLayout();
  check(appUpdateLayout.documentWidth <= 1366 && appUpdateLayout.overflow.length === 0 && appUpdateLayout.sidebarOverflowX <= 1, "P10 app update panel overflows: " + JSON.stringify(appUpdateLayout));
  await evaluate("document.querySelector('.update-panel')?.scrollIntoView({ block: 'start' })");
  await delay(150);
  await capture("ui-g-p10-app-update");
  await evaluate("window.__UAW_MOCK_APP_UPDATE__.setCheckResult({ available_version: '9.9.9', notes: 'Подменённый манифест', last_error: 'signature' })");
  await evaluate("Array.from(document.querySelectorAll('.app-update-group button')).find((button) => button.textContent?.includes('Проверить приложение'))?.click()");
  await waitFor("Boolean(document.querySelector('.app-update-group [role=alert]'))");
  check(await evaluate("(() => { const group = document.querySelector('.app-update-group'); const text = group?.textContent ?? ''; return text.includes('не прошёл проверку подписи') && !text.includes('9.9.9') && !text.includes('Подменённый манифест') && !document.querySelector('.app-update-available') && !text.includes('Скачать и установить'); })()"), "Rejected update signature still offered the version from the substituted manifest: " + await evaluate("document.querySelector('.app-update-group')?.textContent"));

  await evaluate("Array.from(document.querySelectorAll('.sidebar-foot-btn')).find((button) => button.textContent?.includes('О программе'))?.click()");
  await waitFor("Boolean(document.querySelector('#about-title'))");
  check(await evaluate("Boolean(document.querySelector('.about-head')?.textContent?.includes('версия 1.1.0')) && Boolean(document.querySelector('.about-head')?.textContent?.includes('Открытая бета'))"), "About dialog did not show version 1.1.0 with the open-beta label.");
  await evaluate("Array.from(document.querySelectorAll('.about-box button')).find((button) => button.textContent?.includes('Сохранить отчёт об ошибке'))?.click()");
  await waitFor("Boolean(document.querySelector('.diagnostic-dialog .diagnostic-preview'))");
  check(await evaluate("(() => { const dialog = document.querySelector('.diagnostic-dialog'); const link = dialog?.querySelector('a[href*=\"issues/new?template=bug_report.yml\"]'); return dialog?.textContent?.includes('manual.diagnostics') && dialog?.textContent?.includes('# Отчёт об ошибке UAW') && Boolean(link) && Boolean(Array.from(dialog?.querySelectorAll('button') ?? []).find((button) => button.textContent?.includes('Скопировать отчёт'))); })()"), "Diagnostic dialog did not show the preview, event code, copy action and issue-form link.");
  await evaluate("document.querySelectorAll('.diagnostic-includes input')[1]?.click()");
  await delay(350);
  check(await evaluate("window.__UAW_MOCK_DIAGNOSTICS__.lastInput?.include_hardware === false && window.__UAW_MOCK_DIAGNOSTICS__.lastInput?.include_logs === true"), "Diagnostic preview did not honour the hardware opt-out.");
  await evaluate("Array.from(document.querySelectorAll('.diagnostic-dialog button')).find((button) => button.textContent?.includes('Сохранить отчёт об ошибке'))?.click()");
  await waitFor("Boolean(document.querySelector('.diagnostic-dialog [role=status]')?.textContent?.includes('Отчёт сохранён'))");
  const diagnosticLayout = await inspectLayout();
  check(diagnosticLayout.documentWidth <= 1366 && diagnosticLayout.overflow.length === 0, "Diagnostic dialog overflows: " + JSON.stringify(diagnosticLayout));
  await capture("ui-g-diagnostics-report");
  await evaluate("document.querySelector('.diagnostic-dialog .modal-close')?.click()");
  await evaluate("Array.from(document.querySelectorAll('.sidebar-foot-btn')).find((button) => button.textContent?.includes('О программе'))?.click()");
  await waitFor("Boolean(document.querySelector('#about-title'))");
  await evaluate("document.querySelector('.modal-close')?.click()");

  await setStorage({ "uaw-theme": "dark" });
  await reload();
  check(errors.length === 0, "Browser console/runtime errors: " + JSON.stringify(errors));
} finally {
  try {
    await cdp?.send("Browser.close");
  } catch {}
  cdp?.close();
  browser.kill();
  await new Promise((resolveClose) => server.close(resolveClose));
  await delay(500);
  await rm(profileDir, { recursive: true, force: true, maxRetries: 20, retryDelay: 250 }).catch(() => {});
}

if (failures.length) {
  console.error("UI-G browser check failed:");
  for (const failure of failures) console.error("- " + failure);
  process.exitCode = 1;
} else {
  console.log("UI-G browser check passed: dark/light, high contrast, opaque fallback, calm motion, keyboard focus, queue, composer, 4 viewport sizes and 10 locales (including RTL).");
  if (screenshotDir) console.log("Screenshots: " + screenshotDir);
}
