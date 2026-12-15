import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./styles.css";

const stored = localStorage.getItem("theme");
if (stored === "light" || stored === "dark" || stored === "amoled") {
  document.documentElement.dataset.theme = stored;
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
