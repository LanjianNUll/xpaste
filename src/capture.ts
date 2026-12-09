import { createApp } from "vue";
import CaptureOverlay from "./components/CaptureOverlay.vue";

/**
 * 截图浮层入口。
 *
 * 这个页面刻意不引入 Element Plus 和主题样式：它铺满整块显示器显示冻结画面，
 * 任何多余的样式加载都会拖慢"按下快捷键到看见画面"这一段。界面也只有选区和
 * 两个按钮，用原生 CSS 就够了。
 */
createApp(CaptureOverlay).mount("#app");
