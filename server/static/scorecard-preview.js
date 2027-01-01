// Only the browser has the fragment. Keep it out of the preview and HTTP requests.
if (location.hash) {
  location.replace(document.body.dataset.scorecard + location.hash);
}
