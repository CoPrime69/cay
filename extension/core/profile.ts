// Chrome has no API that names a profile's folder, so Cay opens this page once per profile:
// chrome.exe --profile-directory="Profile 2" chrome-extension://<id>/profile.html#Profile%202
// It is not web accessible, so no web page can navigate here.
const name = decodeURIComponent(location.hash.slice(1));
if (/^\P{Cc}{1,64}$/u.test(name)) {
  void chrome.storage.local.set({ profile: name }).then(() => window.close());
}

export {};
