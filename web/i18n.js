// UI language engine for the push dialog.
//
// Message catalogs live in separate files: web/i18n-zh.js and web/i18n-en.js
// register their dictionaries on window.I18N_MESSAGES before this script runs.
// The language follows the plugin's `language` setting (sent as state.lang and
// settings-changed.lang by the backend: zh / en); before the first state
// arrives it guesses from navigator.language (zh* -> Chinese, else English).
(function () {
  "use strict";

  var MESSAGES = (typeof window !== "undefined" && window.I18N_MESSAGES) || {};

  function initialLang() {
    try {
      var tag = "";
      if (typeof navigator !== "undefined") {
        tag = (navigator.languages && navigator.languages.length ? navigator.languages[0] : navigator.language) || "";
      }
      return /^zh(?:[-_]|$)/i.test(String(tag)) ? "zh" : "en";
    } catch (err) {
      return "en";
    }
  }

  var lang = initialLang();

  function has(obj, key) {
    return Object.prototype.hasOwnProperty.call(obj, key);
  }

  function normalize(value) {
    var v = String(value || "").trim().toLowerCase();
    if (v === "zh" || v.indexOf("zh-") === 0 || v.indexOf("zh_") === 0) return "zh";
    return "en";
  }

  // Current language first, then Chinese (the source language), then English.
  function lookup(key) {
    var order = [lang, "zh", "en"];
    for (var i = 0; i < order.length; i++) {
      var dict = MESSAGES[order[i]];
      if (dict && has(dict, key)) return dict[key];
    }
    return key;
  }

  function translate(key, params) {
    if (typeof key !== "string") return key;
    var template = lookup(key);
    if (!params) return template;
    return template.replace(/\{([A-Za-z0-9_]+)\}/g, function (match, name) {
      return has(params, name) ? String(params[name]) : match;
    });
  }

  function applyStatic() {
    if (typeof document === "undefined") return;
    var root = document.documentElement;
    if (!root) return;
    root.lang = lang === "en" ? "en" : "zh-CN";
    var nodes = document.querySelectorAll("[data-i18n]");
    for (var i = 0; i < nodes.length; i++) {
      nodes[i].textContent = translate(nodes[i].getAttribute("data-i18n"));
    }
    var titles = document.querySelectorAll("[data-i18n-title]");
    for (var j = 0; j < titles.length; j++) {
      titles[j].setAttribute("title", translate(titles[j].getAttribute("data-i18n-title")));
    }
    var placeholders = document.querySelectorAll("[data-i18n-placeholder]");
    for (var k = 0; k < placeholders.length; k++) {
      placeholders[k].setAttribute("placeholder", translate(placeholders[k].getAttribute("data-i18n-placeholder")));
    }
    var ariaLabels = document.querySelectorAll("[data-i18n-aria-label]");
    for (var m = 0; m < ariaLabels.length; m++) {
      ariaLabels[m].setAttribute("aria-label", translate(ariaLabels[m].getAttribute("data-i18n-aria-label")));
    }
  }

  window.I18N = {
    t: translate,
    setLang: function (next) {
      lang = normalize(next);
      applyStatic();
    },
    getLang: function () {
      return lang;
    }
  };

  // The script runs at the end of <body>, so the static markup already exists.
  applyStatic();
})();
