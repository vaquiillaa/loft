// Loft: real windows as sheets floating in a bright, soft space.
cbuffer F : register(b0) { float2 res; float2 look; float open; float t; float2 mouse; };
cbuffer C : register(b1) {
  float3 at; float yaw; float2 size; float alpha, hover;   // px, rad, px, 0..1, 0..1
  float2 srcUV; float radius, live;                        // used part of the texture; corner px; 0 = no picture yet
  float3 tint; float closing;                              // average icon colour; 1 while going home
};
Texture2D pic : register(t0);     // card picture, or the frozen desktop in `sky`
Texture2D wall : register(t1);    // wallpaper with mips
Texture2D ui : register(t2);      // Direct2D layer, premultiplied
Texture2D back : register(t3);    // everything below the interface, with mips
SamplerState smp : register(s0);  // anisotropic clamp

static const float EYE = 2100;
struct V { float4 pos : SV_Position; float2 q : TEXCOORD0; float3 w : TEXCOORD1; };

V full(uint i : SV_VertexID) { V o = (V)0; o.pos = float4(i == 1 ? 3 : -1, i == 2 ? -3 : 1, 0, 1); return o; }

float4 project(float3 p) {                                 // mirrors layout.rs
  float2 c = p.xy - res * .5; float sy, cy, sp, cp; sincos(look.x, sy, cy); sincos(look.y, sp, cp);
  float x = c.x * cy + p.z * sy, z = p.z * cy - c.x * sy;
  float y = c.y * cp + z * sp; z = z * cp - c.y * sp;
  float eye = EYE * res.y / 1200, w = max(eye + z, 1) / eye;
  return float4(x / res.x * 2, -y / res.y * 2, .5 * w, w);
}
V card(uint i : SV_VertexID) {
  V o; float2 k = float2(i & 1, i >> 1) * 2 - 1; float pad = 130 * res.y / 1200;
  o.q = k * (size * .5 + pad);
  float s, c; sincos(yaw, s, c);
  o.w = at + float3(o.q.x * c, o.q.y, o.q.x * s);
  o.pos = project(o.w);
  return o;
}
float sd(float2 q, float2 h, float r) { q = abs(q) - h + r; return length(max(q, 0)) + min(max(q.x, q.y), 0) - r; }
float hash(float2 p) { float3 q = frac(p.xyx * .1031); q += dot(q, q.yzx + 33.33); return frac((q.x + q.y) * q.z); }

float2 srcSize(Texture2D t) { float w, h; t.GetDimensions(w, h); return float2(w, h); }

float4 card_ps(V v) : SV_Target {
  float u = res.y / 1200; float2 h = size * .5; float r = min(radius, min(h.x, h.y));
  float d = sd(v.q, h, r), aa = max(fwidth(d), .001);
  float cover = saturate(.5 - d / aa);
  // Two shadows: contact and air. They appear as the window lifts off.
  float lift = open * (1 - closing);
  float near = exp(-max(sd(v.q - float2(0, 8 * u), h, r + 6 * u), 0) / (9 * u)) * .20;
  float air = exp(-max(sd(v.q - float2(0, 34 * u), h - 10 * u, r + 24 * u), 0) / (34 * u)) * .30;
  float shade = saturate(near + air * (1 + .5 * hover)) * lift;
  shade *= smoothstep(130 * u, 90 * u, max(abs(v.q.x) - h.x, abs(v.q.y) - h.y));
  float2 uv = (v.q / size + .5);
  float3 c = lerp(float3(.93, .955, .99), float3(1, .975, .96), uv.y);
  c = lerp(c, tint, .16 + .22 * smoothstep(.75, 0, length(uv - .5)));
  if (live > 0) {                                          // four samples one mip sharper, then a touch of contrast: text stays readable
    float2 p = uv * srcUV, dx = ddx(p), dy = ddy(p);
    float3 s = pic.SampleBias(smp, p + dx * .125 + dy * .375, -1).rgb + pic.SampleBias(smp, p - dx * .125 - dy * .375, -1).rgb
             + pic.SampleBias(smp, p + dx * .375 - dy * .125, -1).rgb + pic.SampleBias(smp, p - dx * .375 + dy * .125, -1).rgb;
    s *= .25;
    float small = saturate(log2(max(length(dx * srcSize(pic)), 1)));   // none at real size: home must match the desktop
    s = saturate(s + (s - pic.SampleBias(smp, p, 1).rgb) * .35 * small);
    c = lerp(c, s, live);
  }
  // A sheet of glass: light from above, and a sheen that travels with the mouse.
  float sheen = smoothstep(.42, 0, abs(uv.x * .8 + uv.y * .35 - .5 - (mouse.x / res.x - .5) * 1.1)) * .055 * lift;
  float rim = smoothstep(2.2 * u, 0, abs(d + 1.1 * u)) * lift;
  c += sheen + rim * lerp(.18, .55, saturate(1 - uv.y * 1.4)) + hover * .025;
  float halo = hover * lift * exp(-max(d, 0) / (16 * u)) * .55 * saturate(d / aa + .5);
  float3 blue = float3(.25, .52, 1);
  float a = cover + (1 - cover) * shade;
  float3 col = c * cover + (1 - cover) * blue * halo;
  return float4(col, saturate(a + (1 - cover) * halo * .6)) * alpha;
}

float4 sky(V v) : SV_Target {
  float2 uv = v.pos.xy / res; float2 m = look * float2(-.10, .10);
  float3 now = pic.Sample(smp, uv).rgb;
  if (open <= .001) return float4(now, 1);
  float3 soft = 0; [unroll] for (int i = 0; i < 6; i++) { float s, c; sincos(i * 1.047 + .3, s, c); soft += wall.SampleLevel(smp, (uv - .5) * .82 + .5 + m + float2(c, s) * .045, 5.5).rgb; }
  soft /= 6;
  soft *= .92 / max(max(soft.r, max(soft.g, soft.b)), .12);          // only its colour: a dark wallpaper must not dirty the light
  float3 air = lerp(float3(.60, .77, .99), float3(1, .84, .75), smoothstep(.05, 1.05, uv.y + .06 * sin(uv.x * 3 + t * .12)));
  float3 c = lerp(air, soft, .34);
  c += .10 * exp(-pow(length((uv - float2(.5 + m.x, .30)) * float2(res.x / res.y, 1)) / .62, 2));   // light behind the wall
  float floorY = .905 + look.y * .25; c -= .045 * smoothstep(floorY - .10, floorY + .12, uv.y);
  float ring = length((v.pos.xy - res * .5) / res.y);
  float o = smoothstep(0, 1, saturate(open * 1.5 - ring * .5));                                       // opens from the centre
  return float4(lerp(now, c, o) + (hash(v.pos.xy) - .5) / 255, 1);
}

// Interface over the scene. The alpha of `ui` between 0.02 and 0.98 is frosted glass: blur what is behind.
float4 compose(V v) : SV_Target {
  float2 uv = v.pos.xy / res; float3 b = back.SampleLevel(smp, uv, 0).rgb; float4 g = ui.SampleLevel(smp, uv, 0);
  float glass = smoothstep(.02, .35, g.a);
  if (glass > 0) { float3 f = 0; [unroll] for (int i = 0; i < 8; i++) { float s, c; sincos(i * .785, s, c); f += back.SampleLevel(smp, uv + float2(c, s) * 15 / res, 4).rgb; }
    b = lerp(b, lerp(f / 8, 1, .10), glass); }
  return float4(b * (1 - g.a) + g.rgb, 1);
}
