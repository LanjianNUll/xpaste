/// <reference types="vite/client" />

// 让 TypeScript 认识 Vite 的资源导入（皮肤背景图等）：
// import springPhoto from "@/assets/skins/spring.jpg";

declare module "element-plus/dist/locale/zh-cn.mjs" {
  import type { Language } from "element-plus/es/locale";
  const zhCn: Language;
  export default zhCn;
}

