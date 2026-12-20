import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import LanguageDetector from "i18next-browser-languagedetector";

import zh_Hans_trans from "./i18n/zh_Hans.json";
import en_trans from "./i18n/en.json";

const resources = {
  en: { translation: en_trans },
  "zh-Hans": { translation: zh_Hans_trans },
};

export const LOCAL_STORAGE_I18N_KEY = "i18nextLng";

console.log("i18n resources:", resources);

const lngDetector = new LanguageDetector(null, {
  order: ["localStorage", "navigator"],
  lookupLocalStorage: LOCAL_STORAGE_I18N_KEY,
});

// Register before init so font selection follows the first resolved language too.
i18n.on("languageChanged", () => {
  document.documentElement.lang = i18n.resolvedLanguage ?? "en";
});

i18n
  .use(initReactI18next) // passes i18n down to react-i18next
  .use(lngDetector)
  .init({
    resources,

    interpolation: {
      escapeValue: false, // react already safes from xss
    },

    fallbackLng: {
      "zh-CN": ["zh-Hans"],
      zh: ["zh-Hans"],
      default: ["en"],
    },
    saveMissing: true, // send not translated keys to endpoint

    missingKeyHandler: function (lng, ns, key, fallbackValue) {
      // Implement your custom logic here, e.g., send to a database, log to console, etc.
      console.log(
        `Missing key: ${key} in language: ${lng}, namespace: ${ns}. Default value: ${fallbackValue}`,
      );
    },
  });

export default i18n;
