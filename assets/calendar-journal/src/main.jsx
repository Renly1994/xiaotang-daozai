import React from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App.jsx";
import "./styles.css";

createRoot(document.getElementById("root")).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
const deskObserver = new ResizeObserver(() => {
  const desk = document.querySelector(".calendar-desk");
  if (desk) window.ipc?.postMessage(JSON.stringify([desk.offsetWidth,desk.offsetHeight]));
});
new MutationObserver((_, observer) => {
  const desk=document.querySelector(".calendar-desk");
  if(desk){deskObserver.observe(desk);observer.disconnect();}
}).observe(document.getElementById("root"),{childList:true,subtree:true});

const notifyHost = message => window.ipc?.postMessage(message);
document.addEventListener("focusin", event => {
  if (event.target.matches("input,textarea")) notifyHost("edit");
});
document.addEventListener("focusout", () => {
  requestAnimationFrame(() => {
    if (!document.activeElement?.matches("input,textarea")) notifyHost("done");
  });
});
let wheelAt = 0;
document.addEventListener("wheel", event => {
  if (event.defaultPrevented || event.ctrlKey || !event.deltaY) return;
  for (let node = event.target; node instanceof HTMLElement; node = node.parentElement) {
    if (node.closest(".option-wheel")) return;
    if (node.id !== "root" && /auto|scroll/.test(getComputedStyle(node).overflowY) && node.scrollHeight > node.clientHeight + 1) return;
  }
  const root = document.getElementById("root");
  if (root.scrollHeight > root.clientHeight + 1 &&
      (event.deltaY > 0 ? root.scrollTop < root.scrollHeight - root.clientHeight - 1 : root.scrollTop > 0)) return;
  const now = performance.now();
  if (now - wheelAt < 350) return;
  wheelAt = now;
  notifyHost(event.deltaY > 0 ? "next" : "prev");
}, {passive:true});
