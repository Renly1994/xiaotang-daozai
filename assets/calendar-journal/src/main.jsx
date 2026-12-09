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
