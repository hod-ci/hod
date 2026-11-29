// Applies the theme picked in the UI before the first paint (the page's
// CSP allows no inline scripts). Without a pick, CSS follows the OS.
try {
  const t = localStorage.getItem('kiln.theme')
  if (t === 'light' || t === 'dark') document.documentElement.dataset.theme = t
} catch {}
