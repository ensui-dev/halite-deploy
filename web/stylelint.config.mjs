// Tokens only (plan section 4): colours and sizes come from the --halite-… variables, never raw
// values in the app's CSS Modules. The same rules as halite-common's.
export default {
  ignoreFiles: ["node_modules/**", ".next/**"],
  rules: {
    "color-no-hex": true,
    "color-named": ["never", { ignore: ["inside-function"] }],
    "function-disallowed-list": ["rgb", "rgba", "hsl", "hsla", "hwb", "lab", "lch", "oklab", "oklch", "color"],
    "declaration-no-important": [true, { severity: "warning" }],
    "length-zero-no-unit": true,
    "block-no-empty": true,
    "no-duplicate-selectors": true,
    "declaration-block-no-duplicate-properties": true,
  },
};
