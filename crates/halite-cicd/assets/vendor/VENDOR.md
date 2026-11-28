# Vendored front-end files

Embedded in the halite-cicd binary and served from the dashboard's own origin (no CDN).
Each file was taken from its npm package after checking the package's published
integrity hash, then extracted unchanged.

| File | Package | Version | npm integrity (sha512) | File SHA-256 | Licence |
|---|---|---|---|---|---|
| htmx.min.js | htmx.org | 2.0.11 | Thx/WtpeOQqSrqBCw/A1cwGJGg4UrVa3+sW0GmrM3p4gJgO89ecH4qtbnyzDDWFvBTqjnIMCgELTNt636dtamA== | d6fdc75f204e6bdefa99b69bf1e6d4ac69b8a364f77929f45c13476b4000f717 | 0BSD |
| htmx-ext-sse.min.js | htmx-ext-sse (dist/sse.min.js) | 2.2.4 | LJmxVhykyflBWgh5PvbRidcyuqMHlgfajmmzumvKctv9puvsufeH6OaejSMZTNTnEI8O2wXXn4ZZtBdpEMqmEQ== | 98a46496de0c3605fbffdce9167ba427bdd9553184f83f149c261891a92c0136 | 0BSD |
| htmx-ext-preload.min.js | htmx-ext-preload (dist/preload.min.js) | 2.1.2 | foD06XAITUUQApCUQnPexyJ6B7+4vFGMQ+t42unTVTGRu/CYHdAAt6oHg7eekPHT7NRnbM5hjnGVKtClryPabg== | 2ac8ccf77deee4f8e87366d6b606085eed755b02513746ead7573395e717d26e | 0BSD |

To update: download the new version's tarball from the npm registry, check its
`dist.integrity`, extract the same file, and update this table and the test in
`src/assets.rs` that pins the SHA-256s.
