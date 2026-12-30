# Compositor shaders

GLSL sources for the Vulkan renderer (`src/gpu.rs`). The build does not
need a shader compiler: the SPIR-V next to each source is committed and
embedded with `include_bytes!`. After editing a shader, regenerate it:

```sh
for s in quad.vert solid.frag texture.frag glass.frag downsample.frag blur.frag encode.frag wallpaper.frag; do
    glslc --target-env=vulkan1.3 -O -o "$s.spv" "$s"
done
```

The `committed_spirv_matches_the_glsl` test recompiles every shader when
`glslc` is installed and fails if a `.spv` is stale.
