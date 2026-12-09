// Points the download buttons at the files of the latest release, and puts the visitor's own
// system first. Without this (no JavaScript, or GitHub not answering) every button still
// leads to the release page.
(function () {
  var ua = navigator.userAgent;
  var os = /Windows/.test(ua)
    ? "windows"
    : /Android|iPhone|iPad/.test(ua)
      ? "phone"
      : /Mac OS X|Macintosh/.test(ua)
        ? "mac"
        : /Linux|X11/.test(ua)
          ? /SteamOS|Steam Deck/i.test(ua)
            ? "steam"
            : "linux"
          : null;
  var names = { windows: "Windows", mac: "Mac", linux: "Linux", steam: "Steam Deck" };
  var main = document.getElementById("main-download");
  var note = document.getElementById("main-note");
  var card = os && document.querySelector('[data-os="' + os + '"]');
  if (card) {
    card.classList.add("yours");
    card.parentNode.insertBefore(card, card.parentNode.firstChild);
    main.textContent = "Download for " + names[os];
  } else if (os === "phone") {
    note.textContent = "Tincan runs on Windows, Mac and Linux for now. A phone app is on the way.";
  }

  fetch("https://api.github.com/repos/timjrobinson/tincan/releases/latest", {
    headers: { Accept: "application/vnd.github+json" },
  })
    .then(function (res) {
      if (!res.ok) throw new Error(res.status);
      return res.json();
    })
    .then(function (release) {
      var assets = release.assets || [];
      document.querySelectorAll("[data-asset]").forEach(function (link) {
        var suffix = link.getAttribute("data-asset");
        var asset = assets.find(function (a) {
          return a.name.slice(-suffix.length) === suffix;
        });
        if (asset) link.href = asset.browser_download_url;
      });
      var version = (release.tag_name || "").replace(/^v/, "");
      if (version) {
        document.getElementById("version").textContent =
          "Version " + version + ", released " + new Date(release.published_at).toLocaleDateString(undefined, { dateStyle: "long" }) + ".";
      }
      var mine = card && card.querySelector("a.button");
      if (mine) {
        main.href = mine.href;
        if (version) note.textContent = "Version " + version + ". Free and open source.";
      }
    })
    .catch(function () {});
})();
