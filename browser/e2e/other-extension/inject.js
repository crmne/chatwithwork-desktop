// A frame of this extension in the page at once, in a closed shadow root as
// 1Password does, and another whenever a field takes focus (its inline menu).
const put = () => {
  const host = document.createElement("div");
  const root = host.attachShadow({ mode: "closed" });
  const frame = document.createElement("iframe");
  frame.src = chrome.runtime.getURL("menu.html");
  frame.style.cssText = "position:fixed;right:0;bottom:0;width:120px;height:60px;border:0";
  root.appendChild(frame);
  document.documentElement.appendChild(host);
};
put();
document.addEventListener("focusin", (event) => { if (event.target instanceof HTMLInputElement) put(); });
