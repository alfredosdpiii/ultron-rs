import "./styles/reset.css";
import "./styles/shell.css";
import { mountRoamShell } from "./boot/index.tsx";

const rootEl = document.getElementById("root");
if (rootEl) {
	void mountRoamShell(rootEl);
}
