/*
 * Runs before the panel itself (a plain script in index.html, ahead of the
 * app's module). A screen whose browser is too old for the panel gets a
 * plain page that says so, in English and Spanish, instead of a broken
 * panel or an empty one: the panel needs `oklch()` and `color-mix()`
 * colors, which arrived in Chrome 111 (Android's WebView too) and Safari
 * 16.4, and an engine much older than that cannot even read the app.
 *
 * Written for old engines on purpose: no `let`, arrows, classes or modules.
 * It sets `data-unsupported` on <html>, which tells the app not to start.
 * Keep the floor in step with `build.target` in vite.config.ts and with
 * the README. The test is src/startup/browser-check.test.ts.
 */
;(function (window, document) {
  'use strict'

  var css = window.CSS
  var supported =
    !!css &&
    typeof css.supports === 'function' &&
    css.supports('color', 'oklch(0.5 0.1 40)') &&
    css.supports('color', 'color-mix(in oklch, red, blue)')
  if (supported) return

  var root = document.documentElement
  root.setAttribute('data-unsupported', '')

  var TEXT = {
    en: {
      lang: 'en',
      title: 'This screen needs an update',
      body: 'Its web browser is too old to show your home. Your home keeps working as usual.',
      steps: [
        'On an Android tablet: open the Play Store and update “Android System WebView” and “Google Chrome”, then open this app again.',
        'On a tablet without the Play Store: look for an update in its own app store or in Settings (system update), then open this app again. If there is none, this tablet cannot show your home, but a newer one can.',
        'On an iPad or iPhone: go to Settings, General, Software Update.',
        'On a computer: update your web browser.',
      ],
    },
    es: {
      lang: 'es',
      title: 'Esta pantalla necesita una actualización',
      body: 'Su navegador es demasiado antiguo para mostrar tu casa. Tu casa sigue funcionando como siempre.',
      steps: [
        'En una tableta Android: abre Play Store, actualiza «Android System WebView» y «Google Chrome», y vuelve a abrir esta app.',
        'En una tableta sin Play Store: busca una actualización en su propia tienda de apps o en Ajustes (actualización del sistema), y vuelve a abrir esta app. Si no hay ninguna, esta tableta no puede mostrar tu casa, pero una más nueva sí.',
        'En un iPad o iPhone: ve a Ajustes, General, Actualización de software.',
        'En un ordenador: actualiza el navegador.',
      ],
    },
  }

  /** The person's language first. */
  function order() {
    var language = String((window.navigator && window.navigator.language) || '').toLowerCase()
    return language.indexOf('es') === 0 ? [TEXT.es, TEXT.en] : [TEXT.en, TEXT.es]
  }

  function element(name, text, style) {
    var node = document.createElement(name)
    if (text) node.appendChild(document.createTextNode(text))
    if (style) node.setAttribute('style', style)
    return node
  }

  function show() {
    var body = document.body
    while (body.firstChild) body.removeChild(body.firstChild)
    body.setAttribute('style', 'margin:0;font-family:sans-serif;line-height:1.4')
    var languages = order()
    for (var i = 0; i < languages.length; i += 1) {
      var text = languages[i]
      var section = element('section', '', 'max-width:40rem;margin:0 auto;padding:2rem 1.5rem')
      section.setAttribute('lang', text.lang)
      section.appendChild(element('h1', text.title, 'font-size:2rem;margin:0 0 1rem'))
      section.appendChild(element('p', text.body, 'font-size:1.25rem;margin:0 0 1rem'))
      var list = element('ul', '', 'font-size:1.25rem;margin:0;padding-left:1.5rem')
      for (var j = 0; j < text.steps.length; j += 1) list.appendChild(element('li', text.steps[j], 'margin-bottom:0.5rem'))
      section.appendChild(list)
      body.appendChild(section)
    }
    document.title = languages[0].title
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', show)
  else show()
})(window, document)
