// The page Cay opens over a new site. Chrome grants optional host access only from a click inside the extension.
const origin = decodeURIComponent(location.hash.slice(1));
document.getElementById("site")!.textContent = new URL(origin).hostname;

function deny(): void {
  void chrome.runtime.sendMessage({ e: "denied", origin }).finally(() => window.close());
}

document.getElementById("allow")!.addEventListener("click", () => {
  // A grant reaches the worker through permissions.onAdded.
  void chrome.permissions.request({ origins: [`${origin}/*`] }).then((yes) => (yes ? window.close() : deny()));
});
document.getElementById("cancel")!.addEventListener("click", deny);

export {};
