import js from "@eslint/js";
import reactHooks from "eslint-plugin-react-hooks";
import tseslint from "typescript-eslint";

export default tseslint.config(
  { ignores: ["dist", "target", "src-tauri", "crates", "site", "node_modules", ".claude"] },
  js.configs.recommended,
  ...tseslint.configs.recommended,
  {
    files: ["src/**/*.{ts,tsx}"],
    plugins: { "react-hooks": reactHooks },
    rules: {
      "react-hooks/rules-of-hooks": "error",
      "react-hooks/exhaustive-deps": "error",
      // The system's tooltip and drop-down are windows of their own, which Steam's game
      // mode mistakes for the app's (see CLAUDE.md). Use `data-tip` and `Picker`.
      "no-restricted-syntax": [
        "error",
        { selector: "JSXOpeningElement[name.name=/^[a-z]/] > JSXAttribute[name.name='title']", message: "No title attributes: use data-tip." },
        { selector: "JSXOpeningElement[name.name='select']", message: "No <select>: use Picker." },
      ],
      "@typescript-eslint/no-unused-vars": ["error", { argsIgnorePattern: "^_" }],
    },
  },
);
