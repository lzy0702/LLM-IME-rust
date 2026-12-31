import fs from "node:fs"
import path from "path"
import tailwindcss from "@tailwindcss/vite"
import react from "@vitejs/plugin-react"
import { defineConfig } from "vite"

// 开发代理跟随服务端实际端口：优先环境变量，其次端口发现文件，最后回退 40001
function resolveApiTarget() {
  const envPort = process.env.LLM_IME_PORT || process.env.PORT
  if (envPort) return `http://127.0.0.1:${envPort}`
  try {
    const dataDir =
      process.env.LLM_IME_DATA_DIR ||
      path.join(process.env.LOCALAPPDATA || "", "llm-ime")
    const info = JSON.parse(
      fs.readFileSync(path.join(dataDir, "runtime", "server.json"), "utf-8"),
    )
    if (typeof info.url === "string" && info.url) return info.url
  } catch {
    // 发现文件不存在时使用默认端口
  }
  return "http://127.0.0.1:40001"
}

// https://vite.dev/config/
export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: {
      "@": path.resolve(__dirname, "./src"),
    },
  },
  server: {
    proxy: {
      "/api": {
        target: resolveApiTarget(),
        changeOrigin: true,
      },
    },
  },
})
