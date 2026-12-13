// Helix 3D CAD Studio: WebGL 2 PBR / Hologram / Overhang / Section-Cut Viewport,
// build123d Parametric Code IDE, manifold3d CSG Booleans, trimesh DFM Audit,
// and Headless Blender Cycles (Apple Silicon Metal) Studio Renderer.
(() => {
  const byId = (id) => document.getElementById(id);
  const esc = (s) =>
    String(s ?? "").replace(/[&<>"']/g, (c) => ({
      "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
    }[c]));

  const TEMPLATES = {
    "atrium-stand-brep": {
      label: "Atrium Headphone Stand (build123d)",
      name: "atrium-stand-brep",
      code: `from build123d import *

# Parametric Atrium Headphone Stand (mm) - DFM optimized with 45 deg bottom chamfer
base_r = 58.0
base_h = 11.0
stem_w = 18.0
stem_d = 12.0
stem_h = 215.0
cradle_w = 64.0
cradle_r = 34.0

with BuildPart() as part:
    # Weighted round base with 45 deg bottom chamfer (zero elephant's foot)
    Cylinder(radius=base_r, height=base_h, align=(Align.CENTER, Align.CENTER, Align.MIN))
    bottom_edges = part.edges().filter_by(lambda e: abs(e.center().Z) < 0.1)
    chamfer(bottom_edges, length=1.2)
    top_base_edges = part.edges().filter_by(lambda e: abs(e.center().Z - base_h) < 0.1)
    fillet(top_base_edges, radius=2.5)

    # Tapered vertical spine column
    with Locations((0, -14, base_h - 1)):
        Box(stem_w, stem_d, stem_h, align=(Align.CENTER, Align.CENTER, Align.MIN))

    # Ergonomic headband cradle arch at top
    with Locations((0, 0, base_h + stem_h - 4)):
        Box(cradle_w, 42, 10, align=(Align.CENTER, Align.CENTER, Align.MIN))
    with Locations((0, 0, base_h + stem_h + 14)):
        with BuildPart(mode=Mode.SUBTRACT):
            Cylinder(radius=cradle_r, height=70, rotation=(0, 90, 0))

    # Rear cable management hook
    with Locations((0, -24, base_h + 62)):
        Box(12, 14, 7)
    with Locations((0, -30, base_h + 68)):
        Box(12, 5, 16)

result = part.part
`,
    },
    "snap-enclosure": {
      label: "Electronics Enclosure Base (build123d)",
      name: "electronics-enclosure",
      code: `from build123d import *

# Parametric Electronics Enclosure Base (mm) - 2.0mm walls, M3 brass heat-set bosses
L, W, H = 96.0, 64.0, 28.0
wall = 2.0
corner_r = 6.0
boss_od = 8.0      # >= 2mm wall around M3 heat-set insert
insert_d = 4.2     # M3 heat-set insert hole (4.0-4.2mm)

with BuildPart() as part:
    with BuildSketch():
        RectangleRounded(L, W, corner_r)
    extrude(amount=H)

    # Bottom 45-degree chamfer for clean FDM first layer
    chamfer(part.faces().sort_by(Axis.Z)[0].edges(), length=0.8)

    # Hollow interior cavity leaving 2mm floor and walls
    top_face = part.faces().sort_by(Axis.Z)[-1]
    offset(amount=-wall, openings=top_face)

    # Four corner M3 heat-set insert bosses
    bx, by = L / 2 - 9.0, W / 2 - 9.0
    with Locations([(bx, by, wall), (-bx, by, wall), (bx, -by, wall), (-bx, -by, wall)]):
        Cylinder(radius=boss_od / 2, height=H - wall - 1.5, align=(Align.CENTER, Align.CENTER, Align.MIN))
    with Locations([(bx, by, H - 7.5), (-bx, by, H - 7.5), (bx, -by, H - 7.5), (-bx, -by, H - 7.5)]):
        Cylinder(radius=insert_d / 2, height=8.0, align=(Align.CENTER, Align.CENTER, Align.MIN), mode=Mode.SUBTRACT)

    # USB-C port cutout on front face
    with Locations((0, -W / 2, 10.5)):
        with BuildSketch(Plane.XZ):
            SlotOverall(10.5, 4.4)
        extrude(amount=8.0, both=True, mode=Mode.SUBTRACT)

result = part.part
`,
    },
    "l-bracket": {
      label: "Reinforced L-Bracket w/ Gussets",
      name: "reinforced-l-bracket",
      code: `from build123d import *

# Structural L-Bracket (mm) - 4.0mm thick plates, twin stiffening gussets, M4 clearance holes (4.4mm)
width = 44.0
arm = 52.0
thick = 4.5
hole_d = 4.4  # M4 clearance (+0.4mm FDM allowance)

with BuildPart() as part:
    # Base plate & vertical plate
    Box(width, arm, thick, align=(Align.CENTER, Align.MIN, Align.MIN))
    Box(width, thick, arm, align=(Align.CENTER, Align.MIN, Align.MIN))

    # Twin triangular stiffening gussets
    for sx in (-width / 2 + 2.5, width / 2 - 2.5):
        with BuildSketch(Plane.YZ.offset(sx)):
            with BuildLine():
                l1 = Line((thick, thick), (arm - 6, thick))
                l2 = Line((arm - 6, thick), (thick, arm - 6))
                l3 = Line((thick, arm - 6), (thick, thick))
            make_face()
        extrude(amount=3.2, both=True)

    # Vertical mounting holes (XY plane)
    with Locations([(-12, 30, 0), (12, 30, 0)]):
        Cylinder(radius=hole_d / 2, height=thick + 2, align=(Align.CENTER, Align.CENTER, Align.MIN), mode=Mode.SUBTRACT)

    # Horizontal mounting holes on vertical arm
    with Locations([(-12, 0, 32), (12, 0, 32)]):
        Cylinder(radius=hole_d / 2, height=thick + 4, rotation=(90, 0, 0), mode=Mode.SUBTRACT)

result = part.part
`,
    },
    "cable-clip": {
      label: "Desk Edge Cable Comb (4-Slot)",
      name: "desk-cable-comb",
      code: `from build123d import *

# Clip-on Desk Edge Cable Organizer (mm) - prints flat on side with zero supports
desk_thick = 25.4   # 1 inch desk + 0.3mm slip clearance
wall = 3.6
depth = 28.0
slots = 4
slot_d = 5.6        # USB-C / power cables
pitch = 12.0
width = slots * pitch + 14.0

with BuildPart() as part:
    # C-clamp body
    with BuildSketch(Plane.YZ):
        with BuildLine():
            pts = [
                (0, 0), (depth, 0), (depth, wall),
                (wall, wall), (wall, wall + desk_thick),
                (depth + 6, wall + desk_thick), (depth + 6, wall * 2 + desk_thick),
                (0, wall * 2 + desk_thick), (0, 0),
            ]
            Polyline(*pts)
        make_face()
    extrude(amount=width / 2, both=True)

    # Cable retention channels along top lip
    top_z = wall * 2 + desk_thick
    for i in range(slots):
        x = (i - (slots - 1) / 2) * pitch
        with Locations((x, depth + 1.5, top_z - 1.5)):
            Cylinder(radius=slot_d / 2, height=wall + 4, mode=Mode.SUBTRACT)
        with Locations((x, depth + 4.8, top_z - 1.5)):
            Box(slot_d * 0.72, 6.0, wall + 4, mode=Mode.SUBTRACT)

result = part.part
`,
    },
    "phone-dock": {
      label: "Angled Desk Phone Dock (65 deg)",
      name: "desk-phone-dock",
      code: `from build123d import *

# Clean 65-degree Angled Phone Dock with Charging Pass-Through Channel (mm)
W = 76.0
D = 88.0
H = 16.0

with BuildPart() as part:
    # Solid wedge base
    with BuildSketch(Plane.YZ):
        with BuildLine():
            Polyline((0, 0), (D, 0), (D, 14), (56, 14), (24, 92), (10, 92), (0, 22), (0, 0))
        make_face()
    extrude(amount=W / 2, both=True)

    # Front lip pocket
    with Locations((0, 62, 16)):
        Box(W + 2, 16, 12, mode=Mode.SUBTRACT)
    with Locations((0, 74, 15)):
        Box(W, 6, 10)

    # Center USB-C cable pass-through channel underneath
    with Locations((0, 44, 0)):
        Box(16, 62, 10, align=(Align.CENTER, Align.CENTER, Align.MIN), mode=Mode.SUBTRACT)
    with Locations((0, 62, 12)):
        Box(16, 18, 26, mode=Mode.SUBTRACT)

    # Bottom 45 deg chamfer
    chamfer(part.faces().sort_by(Axis.Z)[0].edges(), length=1.0)

result = part.part
`,
    },
  };

  const PBR_MATERIALS = {
    anodized_aluminum: { label: "Aluminum", rgb: [0.68, 0.70, 0.75], spec: 0.9, shininess: 48.0, rim: 0.45 },
    matte_black: { label: "Matte Carbon", rgb: [0.16, 0.16, 0.19], spec: 0.35, shininess: 24.0, rim: 0.55 },
    brushed_titanium: { label: "Titanium", rgb: [0.46, 0.45, 0.43], spec: 0.8, shininess: 38.0, rim: 0.45 },
    copper: { label: "Copper", rgb: [0.88, 0.46, 0.28], spec: 0.95, shininess: 54.0, rim: 0.5 },
    ceramic_white: { label: "Ceramic", rgb: [0.88, 0.87, 0.84], spec: 0.55, shininess: 64.0, rim: 0.25 },
    amber_acrylic: { label: "Amber", rgb: [0.95, 0.45, 0.16], spec: 0.85, shininess: 72.0, rim: 0.65 },
    warm_pla: { label: "Warm PLA", rgb: [0.80, 0.40, 0.20], spec: 0.32, shininess: 20.0, rim: 0.35 },
    carbon_fiber: { label: "Obsidian", rgb: [0.10, 0.10, 0.12], spec: 0.6, shininess: 44.0, rim: 0.70 },
  };

  // Minimal Mat4 helpers (column-major WebGL)
  function mat4Perspective(fovRad, aspect, near, far) {
    const f = 1 / Math.tan(fovRad / 2);
    const nf = 1 / (near - far);
    return new Float32Array([
      f / aspect, 0, 0, 0,
      0, f, 0, 0,
      0, 0, (far + near) * nf, -1,
      0, 0, (2 * far * near) * nf, 0,
    ]);
  }
  function mat4LookAt(eye, target, up) {
    let zx = eye[0] - target[0], zy = eye[1] - target[1], zz = eye[2] - target[2];
    let zl = Math.hypot(zx, zy, zz) || 1; zx /= zl; zy /= zl; zz /= zl;
    let xx = up[1] * zz - up[2] * zy, xy = up[2] * zx - up[0] * zz, xz = up[0] * zy - up[1] * zx;
    let xl = Math.hypot(xx, xy, xz) || 1; xx /= xl; xy /= xl; xz /= xl;
    const yx = zy * xz - zz * xy, yy = zz * xx - zx * xz, yz = zx * xy - zy * xx;
    return new Float32Array([
      xx, yx, zx, 0,
      xy, yy, zy, 0,
      xz, yz, zz, 0,
      -(xx * eye[0] + xy * eye[1] + xz * eye[2]),
      -(yx * eye[0] + yy * eye[1] + yz * eye[2]),
      -(zx * eye[0] + zy * eye[1] + zz * eye[2]),
      1,
    ]);
  }
  function mat4Mul(a, b) {
    const out = new Float32Array(16);
    for (let c = 0; c < 4; c++) {
      for (let r = 0; r < 4; r++) {
        out[c * 4 + r] =
          a[0 * 4 + r] * b[c * 4 + 0] +
          a[1 * 4 + r] * b[c * 4 + 1] +
          a[2 * 4 + r] * b[c * 4 + 2] +
          a[3 * 4 + r] * b[c * 4 + 3];
      }
    }
    return out;
  }

  const VS_MESH = `
    attribute vec3 aPos;
    attribute vec3 aNorm;
    uniform mat4 uMvp;
    varying vec3 vPos;
    varying vec3 vNorm;
    void main() {
      vPos = aPos;
      vNorm = normalize(aNorm);
      gl_Position = uMvp * vec4(aPos, 1.0);
    }
  `;
  const FS_MESH = `
    precision highp float;
    varying vec3 vPos;
    varying vec3 vNorm;
    uniform vec3 uCamPos;
    uniform vec3 uBaseColor;
    uniform vec3 uAccent;
    uniform float uSpec;
    uniform float uShininess;
    uniform float uRim;
    uniform int uMode;       // 0=studio, 1=cad, 2=hologram, 3=overhang
    uniform float uClipZ;
    uniform float uMinZ;
    uniform float uMaxZ;
    void main() {
      if (vPos.z > uClipZ) discard;
      vec3 N = normalize(vNorm);
      if (!gl_FrontFacing) N = -N;
      vec3 V = normalize(uCamPos - vPos);
      float ndv = max(dot(N, V), 0.0);
      float fresnel = pow(1.0 - ndv, 2.6);

      vec3 L1 = normalize(vec3(0.55, -0.65, 0.85));
      vec3 L2 = normalize(vec3(-0.70, -0.35, 0.45));
      vec3 L3 = normalize(vec3(-0.20, 0.85, 0.55));
      float d1 = max(dot(N, L1), 0.0);
      float d2 = max(dot(N, L2), 0.0);
      float d3 = max(dot(N, L3), 0.0);
      vec3 H1 = normalize(L1 + V);
      float spec1 = pow(max(dot(N, H1), 0.0), uShininess) * uSpec;

      if (uMode == 2) {
        // Territory Studio Hologram FUI shader
        float scan = 0.86 + 0.14 * sin(vPos.z * 2.4);
        vec3 col = uAccent * (0.20 + d1 * 0.42 + fresnel * 1.15) * scan + vec3(1.0, 0.98, 0.94) * (spec1 * 0.45);
        gl_FragColor = vec4(col, 0.84);
        return;
      }

      if (uMode == 3) {
        // Real-time 3D Printing Overhang Analysis (45 deg amber, 55 deg crimson)
        float aboveBed = step(uMinZ + 0.35, vPos.z);
        vec3 col = vec3(0.24, 0.25, 0.28) * (0.35 + d1 * 0.65 + d2 * 0.25);
        if (aboveBed > 0.5 && N.z < -0.819) {
          col = vec3(0.95, 0.22, 0.24) * (0.55 + 0.45 * ndv);
        } else if (aboveBed > 0.5 && N.z < -0.707) {
          col = vec3(0.98, 0.62, 0.14) * (0.55 + 0.45 * ndv);
        }
        col += uAccent * fresnel * 0.18;
        gl_FragColor = vec4(col, 1.0);
        return;
      }

      if (uMode == 1) {
        // Technical CAD Clay + silhouette rim
        vec3 clay = vec3(0.76, 0.75, 0.72);
        vec3 col = clay * (0.28 + d1 * 0.62 + d2 * 0.24 + d3 * 0.16) + uAccent * (fresnel * 0.32);
        gl_FragColor = vec4(col, 1.0);
        return;
      }

      // Mode 0: Studio 3-point PBR-style lighting
      vec3 keyCol = vec3(1.0, 0.96, 0.90);
      vec3 fillCol = vec3(0.82, 0.89, 1.0);
      vec3 rimCol = mix(vec3(1.0, 0.82, 0.62), uAccent, 0.45);
      vec3 lit = uBaseColor * (0.14 + keyCol * d1 * 0.85 + fillCol * d2 * 0.30 + rimCol * d3 * 0.26);
      lit += keyCol * spec1 * 0.65 + rimCol * fresnel * uRim * 0.55;
      if (!gl_FrontFacing) {
        // Highlight internal section cut wall cleanly
        lit = mix(lit, uAccent * 0.85, 0.45);
      }
      gl_FragColor = vec4(lit, 1.0);
    }
  `;

  const VS_LINE = `
    attribute vec3 aPos;
    attribute vec3 aCol;
    uniform mat4 uMvp;
    varying vec3 vCol;
    void main() {
      vCol = aCol;
      gl_Position = uMvp * vec4(aPos, 1.0);
    }
  `;
  const FS_LINE = `
    precision mediump float;
    varying vec3 vCol;
    uniform float uAlpha;
    void main() {
      gl_FragColor = vec4(vCol, uAlpha);
    }
  `;

  const st = {
    mounted: false,
    models: [],
    activeName: "",
    activeFile: "",
    scene: null,
    selectedPartId: null,
    stats: null,
    dfm: null,
    hasStep: false,
    has3mf: false,
    hasPy: false,
    renders: [],
    mode: "studio",          // studio | cad | hologram | overhang
    material: "anodized_aluminum",
    yaw: 0.72,
    pitch: 0.48,
    dist: 240,
    target: [0, 0, 40],
    boundsMin: [-50, -50, 0],
    boundsMax: [50, 50, 80],
    clipPct: 100,
    autoSpin: false,
    showGrid: true,
    dragging: false,
    panning: false,
    lastX: 0,
    lastY: 0,
    gl: null,
    progMesh: null,
    progLine: null,
    meshBuf: null,
    meshVertCount: 0,
    gridBuf: null,
    gridVertCount: 0,
    axisBuf: null,
    panelTab: "code",
  };

  function compileShader(gl, type, src) {
    const sh = gl.createShader(type);
    gl.shaderSource(sh, src);
    gl.compileShader(sh);
    if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
      console.error("Shader compile error:", gl.getShaderInfoLog(sh));
      return null;
    }
    return sh;
  }
  function createProgram(gl, vsSrc, fsSrc) {
    const vs = compileShader(gl, gl.VERTEX_SHADER, vsSrc);
    const fs = compileShader(gl, gl.FRAGMENT_SHADER, fsSrc);
    if (!vs || !fs) return null;
    const p = gl.createProgram();
    gl.attachShader(p, vs);
    gl.attachShader(p, fs);
    gl.linkProgram(p);
    if (!gl.getProgramParameter(p, gl.LINK_STATUS)) {
      console.error("Program link error:", gl.getProgramInfoLog(p));
      return null;
    }
    return p;
  }

  function initWebGL() {
    const canvas = byId("cad-canvas");
    if (!canvas) return;
    const gl = canvas.getContext("webgl2", { antialias: true, alpha: true })
      || canvas.getContext("webgl", { antialias: true, alpha: true });
    if (!gl) return;
    st.gl = gl;
    st.progMesh = createProgram(gl, VS_MESH, FS_MESH);
    st.progLine = createProgram(gl, VS_LINE, FS_LINE);

    // Build 256x256mm FDM build plate grid (Z=0) with 10mm minor & 50mm major ticks
    const grid = [];
    const half = 128;
    const pushLine = (a, b, col) => {
      grid.push(a[0], a[1], a[2], col[0], col[1], col[2], b[0], b[1], b[2], col[0], col[1], col[2]);
    };
    for (let v = -120; v <= 120; v += 10) {
      const major = v % 50 === 0;
      const c = major ? [0.32, 0.30, 0.28] : [0.16, 0.15, 0.15];
      pushLine([v, -half, 0], [v, half, 0], c);
      pushLine([-half, v, 0], [half, v, 0], c);
    }
    // Outer 256mm build plate boundary
    const border = [0.55, 0.45, 0.35];
    pushLine([-half, -half, 0], [half, -half, 0], border);
    pushLine([half, -half, 0], [half, half, 0], border);
    pushLine([half, half, 0], [-half, half, 0], border);
    pushLine([-half, half, 0], [-half, -half, 0], border);

    st.gridBuf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, st.gridBuf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(grid), gl.STATIC_DRAW);
    st.gridVertCount = grid.length / 6;

    // XYZ axis triad at origin (40mm arms)
    const ax = [
      0, 0, 0.15, 0.95, 0.28, 0.28,  45, 0, 0.15, 0.95, 0.28, 0.28,
      0, 0, 0.15, 0.25, 0.88, 0.48,  0, 45, 0.15, 0.25, 0.88, 0.48,
      0, 0, 0.15, 0.42, 0.65, 1.00,  0, 0, 45.15, 0.42, 0.65, 1.00,
    ];
    st.axisBuf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, st.axisBuf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(ax), gl.STATIC_DRAW);
  }

  function uploadMeshBuffer(float32Arr) {
    const gl = st.gl;
    if (!gl) return;
    if (!st.meshBuf) st.meshBuf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, st.meshBuf);
    gl.bufferData(gl.ARRAY_BUFFER, float32Arr, gl.STATIC_DRAW);
    st.meshVertCount = Math.floor(float32Arr.length / 6);
  }

  function fitCamera() {
    const sx = st.boundsMax[0] - st.boundsMin[0];
    const sy = st.boundsMax[1] - st.boundsMin[1];
    const sz = st.boundsMax[2] - st.boundsMin[2];
    const cx = (st.boundsMin[0] + st.boundsMax[0]) * 0.5;
    const cy = (st.boundsMin[1] + st.boundsMax[1]) * 0.5;
    const cz = (st.boundsMin[2] + st.boundsMax[2]) * 0.5;
    st.target = [cx, cy, cz];
    const rad = Math.max(Math.hypot(sx, sy, sz) * 0.5, 25);
    st.dist = rad * 2.55;
  }

  function renderFrame(accentR, accentG, accentB) {
    const gl = st.gl;
    const canvas = byId("cad-canvas");
    if (!gl || !canvas || !st.progMesh) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const w = Math.max(100, Math.round(canvas.clientWidth * dpr));
    const h = Math.max(100, Math.round(canvas.clientHeight * dpr));
    if (canvas.width !== w || canvas.height !== h) { canvas.width = w; canvas.height = h; }

    if (st.autoSpin && !st.dragging) st.yaw += 0.0045;

    gl.viewport(0, 0, w, h);
    gl.clearColor(0.032, 0.032, 0.039, 1.0);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.enable(gl.DEPTH_TEST);

    const cp = Math.cos(st.pitch), sp = Math.sin(st.pitch);
    const cy = Math.cos(st.yaw), sy = Math.sin(st.yaw);
    const eye = [
      st.target[0] + st.dist * cp * cy,
      st.target[1] + st.dist * cp * sy,
      st.target[2] + st.dist * sp,
    ];
    const proj = mat4Perspective(42 * Math.PI / 180, w / h, 0.5, 5000);
    const view = mat4LookAt(eye, st.target, [0, 0, 1]);
    const mvp = mat4Mul(proj, view);

    // 1. Grid + XYZ Axis Triad
    if (st.showGrid && st.progLine) {
      gl.useProgram(st.progLine);
      gl.uniformMatrix4fv(gl.getUniformLocation(st.progLine, "uMvp"), false, mvp);
      const aPos = gl.getAttribLocation(st.progLine, "aPos");
      const aCol = gl.getAttribLocation(st.progLine, "aCol");
      gl.enableVertexAttribArray(aPos);
      gl.enableVertexAttribArray(aCol);

      gl.uniform1f(gl.getUniformLocation(st.progLine, "uAlpha"), 0.55);
      gl.bindBuffer(gl.ARRAY_BUFFER, st.gridBuf);
      gl.vertexAttribPointer(aPos, 3, gl.FLOAT, false, 24, 0);
      gl.vertexAttribPointer(aCol, 3, gl.FLOAT, false, 24, 12);
      gl.drawArrays(gl.LINES, 0, st.gridVertCount);

      gl.uniform1f(gl.getUniformLocation(st.progLine, "uAlpha"), 0.95);
      gl.bindBuffer(gl.ARRAY_BUFFER, st.axisBuf);
      gl.vertexAttribPointer(aPos, 3, gl.FLOAT, false, 24, 0);
      gl.vertexAttribPointer(aCol, 3, gl.FLOAT, false, 24, 12);
      gl.drawArrays(gl.LINES, 0, 6);
    }

    // 2. 3D CAD Mesh
    if (st.meshBuf && st.meshVertCount > 0) {
      gl.useProgram(st.progMesh);
      gl.uniformMatrix4fv(gl.getUniformLocation(st.progMesh, "uMvp"), false, mvp);
      gl.uniform3fv(gl.getUniformLocation(st.progMesh, "uCamPos"), new Float32Array(eye));
      const mat = PBR_MATERIALS[st.material] || PBR_MATERIALS.anodized_aluminum;
      gl.uniform3fv(gl.getUniformLocation(st.progMesh, "uBaseColor"), new Float32Array(mat.rgb));
      gl.uniform3fv(gl.getUniformLocation(st.progMesh, "uAccent"), new Float32Array([accentR / 255, accentG / 255, accentB / 255]));
      gl.uniform1f(gl.getUniformLocation(st.progMesh, "uSpec"), mat.spec);
      gl.uniform1f(gl.getUniformLocation(st.progMesh, "uShininess"), mat.shininess);
      gl.uniform1f(gl.getUniformLocation(st.progMesh, "uRim"), mat.rim);
      const modeInt = st.mode === "cad" ? 1 : st.mode === "hologram" ? 2 : st.mode === "overhang" ? 3 : 0;
      gl.uniform1i(gl.getUniformLocation(st.progMesh, "uMode"), modeInt);

      const minZ = st.boundsMin[2];
      const maxZ = st.boundsMax[2];
      const clipZ = st.clipPct >= 100 ? maxZ + 1000 : minZ + ((maxZ - minZ) * (st.clipPct / 100));
      gl.uniform1f(gl.getUniformLocation(st.progMesh, "uClipZ"), clipZ);
      gl.uniform1f(gl.getUniformLocation(st.progMesh, "uMinZ"), minZ);
      gl.uniform1f(gl.getUniformLocation(st.progMesh, "uMaxZ"), maxZ);

      if (modeInt === 2) {
        gl.enable(gl.BLEND);
        gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
      } else {
        gl.disable(gl.BLEND);
      }

      gl.bindBuffer(gl.ARRAY_BUFFER, st.meshBuf);
      const aPos = gl.getAttribLocation(st.progMesh, "aPos");
      const aNorm = gl.getAttribLocation(st.progMesh, "aNorm");
      gl.enableVertexAttribArray(aPos);
      gl.enableVertexAttribArray(aNorm);
      gl.vertexAttribPointer(aPos, 3, gl.FLOAT, false, 24, 0);
      gl.vertexAttribPointer(aNorm, 3, gl.FLOAT, false, 24, 12);
      gl.drawArrays(gl.TRIANGLES, 0, st.meshVertCount);
      gl.disable(gl.BLEND);
    }
  }

  function setStatus(msg, isErr = false) {
    const el = byId("cad-status");
    if (!el) return;
    el.textContent = msg;
    el.style.color = isErr ? "#fca5a5" : "var(--ok)";
  }

  function renderTelemetry() {
    const el = byId("cad-telemetry");
    if (!el || !st.stats) return;
    const s = st.stats;
    const sz = s.size_mm || [0, 0, 0];
    const badges = [
      st.hasStep ? "STEP" : "",
      st.has3mf ? "3MF" : "",
      st.hasPy ? "BUILD123D" : "",
      st.scene ? "SCENE" : "",
    ].filter(Boolean).join(" · ");
    el.innerHTML =
      `<div>MODEL // <strong>${esc(st.activeName)}</strong> ${badges ? `<span style="color:var(--muted)">[${badges}]</span>` : ""}</div>` +
      `<div>DIM // <strong>${sz[0]} × ${sz[1]} × ${sz[2]} mm</strong> &nbsp; TRIS // <strong>${(s.triangles || 0).toLocaleString()}</strong></div>` +
      `<div>VOL // <strong>${s.volume_cm3 ?? 0} cm³</strong> &nbsp; AREA // <strong>${s.surface_area_cm2 ?? 0} cm²</strong></div>`;

    if (byId("cad-dl-step")) byId("cad-dl-step").style.display = st.hasStep ? "" : "none";
    if (byId("cad-dl-3mf")) byId("cad-dl-3mf").style.display = st.has3mf ? "" : "none";
    if (byId("cad-dl-py")) byId("cad-dl-py").style.display = st.hasPy ? "" : "none";
  }

  function renderDfmPanel(dfm) {
    const box = byId("cad-dfm-out");
    if (!box) return;
    if (!dfm) {
      box.innerHTML = '<div style="font-size:12px;color:var(--muted)">Click <b>Run DFM Audit</b> to inspect watertightness, overhangs, filament weight, and bed fit.</div>';
      return;
    }
    const checks = (dfm.checks || []).map((c) => {
      const cls = c.level === "pass" ? "ok" : c.level === "fail" ? "hot" : "go";
      return `<div style="display:flex;gap:7px;align-items:flex-start;padding:5px 0;border-bottom:1px solid var(--border);font-size:12px">` +
        `<span class="at-tag ${cls}">${esc(c.level)}</span><span>${esc(c.msg)}</span></div>`;
    }).join("");
    box.innerHTML =
      `<div class="cad-kv-grid">` +
      `  <div><span>Watertight</span><strong>${dfm.watertight ? "YES" : "NO"}</strong></div>` +
      `  <div><span>Est. PLA</span><strong>${dfm.est_pla_grams} g</strong></div>` +
      `  <div><span>Overhang &gt;45&deg;</span><strong>${dfm.overhang_45_pct}%</strong></div>` +
      `  <div><span>Overhang &gt;55&deg;</span><strong>${dfm.overhang_55_pct}%</strong></div>` +
      `  <div><span>Bed Contact</span><strong>${dfm.bed_contact_cm2} cm²</strong></div>` +
      `  <div><span>Bodies</span><strong>${dfm.bodies}</strong></div>` +
      `</div>` +
      `<div style="margin-top:8px">${checks}</div>`;
  }

  function renderGallery() {
    const box = byId("cad-render-gallery");
    if (!box) return;
    if (!st.renders.length) {
      box.innerHTML = '<div style="font-size:12px;color:var(--muted)">No studio renders for this model yet. Click <b>Render on Metal GPU</b> above.</div>';
      return;
    }
    box.innerHTML = st.renders.slice().reverse().map((url) =>
      `<div style="margin-top:8px;border:1px solid var(--border);border-radius:3px;overflow:hidden;background:#070709">` +
      `  <img src="${esc(url)}?t=${Date.now()}" alt="Blender Studio Render" style="width:100%;display:block">` +
      `  <div style="display:flex;justify-content:space-between;align-items:center;padding:5px 8px;font-family:var(--font-mono);font-size:10.5px;color:var(--muted)">` +
      `    <span>${esc(url.split("/").pop())}</span>` +
      `    <a href="${esc(url)}" download style="color:var(--accent);text-decoration:none">DOWNLOAD PNG</a>` +
      `  </div>` +
      `</div>`,
    ).join("");
  }

  function renderPartsList() {
    const listEl = byId("cad-parts-list");
    const countEl = byId("cad-parts-count");
    const sec = byId("cad-parts-section");
    const ed = byId("cad-part-editor");
    if (!listEl) return;
    if (!st.scene || !Array.isArray(st.scene.parts)) {
      sec.style.display = "none";
      ed.style.display = "none";
      return;
    }
    sec.style.display = "flex";
    countEl.textContent = String(st.scene.parts.length);
    listEl.innerHTML = st.scene.parts.map((p) =>
      `<div class="cad-part-row ${p.id === st.selectedPartId ? "active" : ""}" data-pid="${esc(p.id)}">` +
      `<span>${esc(p.name)}</span><span style="font-family:var(--font-mono);font-size:10px;color:var(--accent)">${esc(p.shape.toUpperCase())}</span></div>`,
    ).join("");
    listEl.querySelectorAll("[data-pid]").forEach((row) => {
      row.onclick = () => { st.selectedPartId = row.dataset.pid; renderPartsList(); populatePartEditor(); };
    });
    populatePartEditor();
  }

  function populatePartEditor() {
    const ed = byId("cad-part-editor");
    if (!ed) return;
    const part = st.scene?.parts?.find((p) => p.id === st.selectedPartId);
    if (!part) { ed.style.display = "none"; return; }
    ed.style.display = "flex";
    byId("cp-name").value = part.name || "";
    const pos = part.pos || [0, 0, 0];
    const rot = part.rot_deg || [0, 0, 0];
    byId("cp-px").value = pos[0]; byId("cp-py").value = pos[1]; byId("cp-pz").value = pos[2];
    byId("cp-rx").value = rot[0]; byId("cp-ry").value = rot[1]; byId("cp-rz").value = rot[2];

    const keys = {
      box: [["w", "W"], ["d", "D"], ["h", "H"]],
      cylinder: [["r", "R"], ["h", "H"], ["segs", "SEGS"]],
      tube: [["r_outer", "R OUT"], ["r_inner", "R IN"], ["h", "H"]],
      cone: [["r_bottom", "R BOT"], ["r_top", "R TOP"], ["h", "H"]],
      sphere: [["r", "R"], ["segs", "SEGS"]],
      torus: [["r_major", "R MAJ"], ["r_minor", "R MIN"], ["arc_deg", "ARC"]],
    }[part.shape] || [["w", "W"], ["d", "D"], ["h", "H"]];
    const dims = byId("cp-dims-grid");
    dims.innerHTML = keys.map(([k, lbl]) =>
      `<div><label>${lbl}</label><input type="number" step="1" data-pdim="${k}" value="${part.params?.[k] ?? 20}"></div>`,
    ).join("");
  }

  function readPartEditorIntoScene() {
    const part = st.scene?.parts?.find((p) => p.id === st.selectedPartId);
    if (!part) return;
    part.name = byId("cp-name").value.trim() || part.name;
    part.pos = [Number(byId("cp-px").value) || 0, Number(byId("cp-py").value) || 0, Number(byId("cp-pz").value) || 0];
    part.rot_deg = [Number(byId("cp-rx").value) || 0, Number(byId("cp-ry").value) || 0, Number(byId("cp-rz").value) || 0];
    part.params = part.params || {};
    byId("cp-dims-grid").querySelectorAll("[data-pdim]").forEach((inp) => {
      part.params[inp.dataset.pdim] = Number(inp.value) || 0;
    });
  }

  async function loadModelList(keepSelection = true) {
    const res = await fetch("/api/cad/models").then((r) => r.json()).catch(() => ({ models: [] }));
    st.models = res.models || [];
    const sel = byId("cad-model-select");
    const boolB = byId("cad-bool-b");
    if (sel) {
      sel.innerHTML = st.models.map((m) => `<option value="${esc(m.name)}">${esc(m.name)}${m.has_py ? " [PY]" : ""}${m.has_step ? " [STEP]" : ""}</option>`).join("");
    }
    if (boolB) {
      boolB.innerHTML = st.models.map((m) => `<option value="${esc(m.name)}.stl">${esc(m.name)}</option>`).join("");
    }
    if (byId("cad-count")) byId("cad-count").textContent = String(st.models.length || "CAD");
    const target = keepSelection && st.activeName && st.models.some((m) => m.name === st.activeName)
      ? st.activeName
      : (st.models[0]?.name || "");
    if (target) {
      if (sel) sel.value = target;
      await openModel(target);
    }
  }

  async function openModel(name) {
    setStatus(`Loading ${name}...`);
    const meta = await fetch(`/api/cad/model/${encodeURIComponent(name)}`).then((r) => r.json()).catch(() => null);
    if (!meta || !meta.ok) {
      setStatus(meta?.error || "Failed to load model.", true);
      return;
    }
    st.activeName = meta.name;
    st.activeFile = meta.file;
    st.scene = meta.scene || null;
    st.stats = meta.stats || null;
    st.hasStep = Boolean(meta.has_step);
    st.has3mf = Boolean(meta.has_3mf);
    st.hasPy = Boolean(meta.has_py);
    st.renders = meta.renders || [];
    st.selectedPartId = st.scene?.parts?.[0]?.id || null;

    if (st.stats?.bounds_min_mm && st.stats?.bounds_max_mm) {
      st.boundsMin = st.stats.bounds_min_mm;
      st.boundsMax = st.stats.bounds_max_mm;
    }

    // Fetch packed Float32Array mesh stream for WebGL 2
    const meshResp = await fetch(`${meta.mesh_url}?t=${Date.now()}`);
    if (meshResp.ok) {
      const buf = await meshResp.arrayBuffer();
      uploadMeshBuffer(new Float32Array(buf));
    }

    if (byId("cad-code-name")) byId("cad-code-name").value = st.activeName;
    if (byId("cad-code-editor") && meta.script) {
      byId("cad-code-editor").value = meta.script;
    }

    fitCamera();
    renderTelemetry();
    renderPartsList();
    renderGallery();
    renderDfmPanel(null);
    setStatus(`Loaded ${st.activeFile} (${(st.stats?.triangles || 0).toLocaleString()} tris)`);
  }

  function switchPanelTab(tab) {
    st.panelTab = tab;
    document.querySelectorAll("[data-cad-tab]").forEach((b) => b.classList.toggle("active", b.dataset.cadTab === tab));
    document.querySelectorAll("[data-cad-pane]").forEach((p) => {
      p.style.display = p.dataset.cadPane === tab ? "flex" : "none";
    });
  }

  function wireControls() {
    const stage = byId("cad-stage");
    const canvas = byId("cad-canvas");
    if (canvas) {
      canvas.addEventListener("contextmenu", (e) => e.preventDefault());
      canvas.addEventListener("pointerdown", (e) => {
        st.dragging = true;
        st.panning = e.button === 2 || e.shiftKey;
        st.lastX = e.clientX;
        st.lastY = e.clientY;
        canvas.setPointerCapture(e.pointerId);
      });
      canvas.addEventListener("pointermove", (e) => {
        if (!st.dragging) return;
        const dx = e.clientX - st.lastX;
        const dy = e.clientY - st.lastY;
        st.lastX = e.clientX;
        st.lastY = e.clientY;
        if (st.panning) {
          const s = st.dist * 0.0014;
          const sy = Math.sin(st.yaw), cy = Math.cos(st.yaw);
          st.target[0] += (sy * dx) * s;
          st.target[1] -= (cy * dx) * s;
          st.target[2] += dy * s;
        } else {
          st.yaw -= dx * 0.008;
          st.pitch = Math.max(-1.48, Math.min(1.48, st.pitch + dy * 0.008));
        }
      });
      canvas.addEventListener("pointerup", () => { st.dragging = false; });
      canvas.addEventListener("dblclick", () => { fitCamera(); st.yaw = 0.72; st.pitch = 0.48; });
      canvas.addEventListener("wheel", (e) => {
        e.preventDefault();
        st.dist = Math.max(20, Math.min(2000, st.dist * (e.deltaY > 0 ? 1.1 : 0.9)));
      }, { passive: false });
    }

    if (stage) {
      stage.addEventListener("dragover", (e) => { e.preventDefault(); stage.classList.add("dragover"); });
      stage.addEventListener("dragleave", () => stage.classList.remove("dragover"));
      stage.addEventListener("drop", async (e) => {
        e.preventDefault();
        stage.classList.remove("dragover");
        const f = e.dataTransfer?.files?.[0];
        if (f) await uploadFile(f);
      });
    }

    // View mode buttons (Studio / CAD / Hologram / Overhang)
    document.querySelectorAll("[data-cad-mode]").forEach((b) => {
      b.onclick = () => {
        st.mode = b.dataset.cadMode;
        document.querySelectorAll("[data-cad-mode]").forEach((x) => x.classList.toggle("primary", x === b));
      };
    });

    // Camera presets
    document.querySelectorAll("[data-cad-cam]").forEach((b) => {
      b.onclick = () => {
        const v = b.dataset.cadCam;
        if (v === "iso") { st.yaw = 0.72; st.pitch = 0.48; fitCamera(); }
        else if (v === "top") { st.yaw = 0.0; st.pitch = 1.46; fitCamera(); }
        else if (v === "front") { st.yaw = -Math.PI / 2; st.pitch = 0.04; fitCamera(); }
        else if (v === "right") { st.yaw = 0.0; st.pitch = 0.04; fitCamera(); }
        else if (v === "fit") { fitCamera(); }
      };
    });

    if (byId("cad-spin")) {
      byId("cad-spin").onclick = () => {
        st.autoSpin = !st.autoSpin;
        byId("cad-spin").classList.toggle("primary", st.autoSpin);
      };
    }
    if (byId("cad-grid")) {
      byId("cad-grid").onclick = () => {
        st.showGrid = !st.showGrid;
        byId("cad-grid").classList.toggle("primary", st.showGrid);
      };
    }
    if (byId("cad-clip")) {
      byId("cad-clip").oninput = (e) => {
        st.clipPct = Number(e.target.value);
        if (byId("cad-clip-val")) byId("cad-clip-val").textContent = st.clipPct >= 100 ? "OFF" : `${st.clipPct}%`;
      };
    }
    if (byId("cad-mat-select")) {
      byId("cad-mat-select").onchange = (e) => { st.material = e.target.value; };
    }
    if (byId("cad-model-select")) {
      byId("cad-model-select").onchange = (e) => openModel(e.target.value);
    }
    if (byId("cad-upload-btn")) {
      byId("cad-upload-btn").onclick = () => byId("cad-upload-input").click();
      byId("cad-upload-input").onchange = async (e) => {
        const f = e.target.files?.[0];
        if (f) await uploadFile(f);
        e.target.value = "";
      };
    }

    // Right panel tabs
    document.querySelectorAll("[data-cad-tab]").forEach((b) => {
      b.onclick = () => switchPanelTab(b.dataset.cadTab);
    });

    // Parametric build123d templates
    const tplSel = byId("cad-template-select");
    if (tplSel) {
      tplSel.innerHTML = `<option value="">Load build123d template...</option>` +
        Object.entries(TEMPLATES).map(([k, v]) => `<option value="${k}">${esc(v.label)}</option>`).join("");
      tplSel.onchange = () => {
        const t = TEMPLATES[tplSel.value];
        if (!t) return;
        byId("cad-code-name").value = t.name;
        byId("cad-code-editor").value = t.code;
        tplSel.value = "";
      };
    }

    // Run build123d script
    if (byId("cad-run-script")) {
      byId("cad-run-script").onclick = async () => {
        const name = (byId("cad-code-name").value || st.activeName || "part").trim();
        const script = byId("cad-code-editor").value;
        if (!script.trim()) return;
        byId("cad-run-script").disabled = true;
        setStatus("Compiling build123d B-Rep -> STL + STEP + 3MF...");
        try {
          const res = await fetch("/api/cad/script", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ name, script }),
          }).then((r) => r.json());
          if (!res.ok) {
            setStatus(res.error || "Script failed", true);
            if (byId("cad-code-log")) byId("cad-code-log").textContent = res.traceback || res.stderr || res.error || "";
            return;
          }
          if (byId("cad-code-log")) byId("cad-code-log").textContent = `Built ${res.name} in ${res.elapsed_s}s (${res.dfm?.triangles || 0} tris, STEP+STL+3MF exported).`;
          st.activeName = res.name;
          await loadModelList(true);
          renderDfmPanel(res.dfm);
          setStatus(`Built ${res.name} (${res.elapsed_s}s)`);
        } catch (e) {
          setStatus(String(e), true);
        } finally {
          byId("cad-run-script").disabled = false;
        }
      };
    }

    // Primitive scene builder
    document.querySelectorAll("[data-add-shape]").forEach((btn) => {
      btn.onclick = async () => {
        if (!st.scene) st.scene = { name: st.activeName || "custom-assembly", notes: "", parts: [] };
        const shape = btn.dataset.addShape;
        const defaults = {
          box: { w: 40, d: 40, h: 16 }, cylinder: { r: 16, h: 45, segs: 36 },
          tube: { r_outer: 24, r_inner: 18, h: 30, segs: 36 }, cone: { r_bottom: 22, r_top: 8, h: 36, segs: 36 },
          sphere: { r: 18, segs: 24 }, torus: { r_major: 26, r_minor: 6, arc_deg: 180, segs_u: 32, segs_v: 16 },
        }[shape] || { w: 30, d: 30, h: 20 };
        const id = `part_${Date.now().toString(36)}`;
        st.scene.parts.push({ id, name: `${shape} ${st.scene.parts.length + 1}`, shape, pos: [0, 0, 20], rot_deg: [0, 0, 0], scale: [1, 1, 1], params: defaults });
        st.selectedPartId = id;
        renderPartsList();
        await saveScene();
      };
    });
    if (byId("cad-save-scene")) byId("cad-save-scene").onclick = () => { readPartEditorIntoScene(); saveScene(); };
    if (byId("cp-delete")) {
      byId("cp-delete").onclick = async () => {
        if (!st.scene) return;
        st.scene.parts = st.scene.parts.filter((p) => p.id !== st.selectedPartId);
        st.selectedPartId = st.scene.parts[0]?.id || null;
        renderPartsList();
        await saveScene();
      };
    }

    // Mesh transforms
    const applyTx = async (payload) => {
      if (!st.activeFile) return;
      setStatus("Transforming mesh...");
      const res = await fetch("/api/cad/transform", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ path: st.activeFile, output_name: st.activeName, ...payload }),
      }).then((r) => r.json());
      if (res.ok) await openModel(st.activeName);
      else setStatus(res.error || "Transform failed", true);
    };
    if (byId("cad-tx-bed")) byId("cad-tx-bed").onclick = () => applyTx({ center_bed: true });
    if (byId("cad-tx-rot90")) byId("cad-tx-rot90").onclick = () => applyTx({ rot_deg: [90, 0, 0], center_bed: true });
    if (byId("cad-tx-mirror")) byId("cad-tx-mirror").onclick = () => applyTx({ mirror_x: true, center_bed: true });
    if (byId("cad-tx-apply-scale")) byId("cad-tx-apply-scale").onclick = () => applyTx({ scale: Number(byId("cad-tx-scale").value) || 1.0, center_bed: true });

    // manifold3d CSG Boolean
    if (byId("cad-bool-run")) {
      byId("cad-bool-run").onclick = async () => {
        const bFile = byId("cad-bool-b").value;
        const op = byId("cad-bool-op").value;
        const outName = (byId("cad-bool-out").value || `${st.activeName}-${op}`).trim();
        if (!st.activeFile || !bFile) return;
        byId("cad-bool-run").disabled = true;
        setStatus(`Running manifold3d ${op}...`);
        try {
          const res = await fetch("/api/cad/boolean", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ a: st.activeFile, b: bFile, op, output_name: outName, center_bed: true }),
          }).then((r) => r.json());
          if (!res.ok) { setStatus(res.error || "Boolean failed", true); return; }
          st.activeName = res.name;
          await loadModelList(true);
          renderDfmPanel(res.dfm);
          setStatus(`Boolean ${op} saved as ${res.name}`);
        } finally {
          byId("cad-bool-run").disabled = false;
        }
      };
    }

    // DFM Audit & Repair
    const runDfm = async (repair) => {
      if (!st.activeFile) return;
      setStatus(repair ? "Repairing mesh..." : "Running trimesh DFM audit...");
      const res = await fetch("/api/cad/dfm", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ path: st.activeFile, repair }),
      }).then((r) => r.json());
      if (!res.ok) { setStatus(res.error || "DFM failed", true); return; }
      renderDfmPanel(res.dfm);
      if (repair) await openModel(st.activeName);
      setStatus(repair ? "Mesh repaired and audited." : "DFM audit complete.");
    };
    if (byId("cad-dfm-run")) byId("cad-dfm-run").onclick = () => runDfm(false);
    if (byId("cad-dfm-repair")) byId("cad-dfm-repair").onclick = () => runDfm(true);

    // Headless Blender Cycles Metal Render
    if (byId("cad-render-go")) {
      byId("cad-render-go").onclick = async () => {
        if (!st.activeFile) return;
        byId("cad-render-go").disabled = true;
        const preset = byId("cad-ren-preset").value;
        const material = byId("cad-ren-mat").value;
        const samples = Number(byId("cad-ren-samples").value) || 32;
        setStatus(`Rendering in Blender Cycles (${samples} samples, M6 Metal)...`);
        try {
          const res = await fetch("/api/cad/render", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ path: st.activeFile, preset, material, samples, res: 1024 }),
          }).then((r) => r.json());
          if (!res.ok) { setStatus(res.error || "Render failed", true); return; }
          if (res.render_url && !st.renders.includes(res.render_url)) st.renders.push(res.render_url);
          renderGallery();
          setStatus(`Rendered in ${res.elapsed_s}s (${Math.round((res.bytes || 0) / 1024)} KB PNG)`);
        } finally {
          byId("cad-render-go").disabled = false;
        }
      };
    }

    // Export Downloads
    const dl = (ext) => { if (st.activeName) window.location.href = `/api/cad/download/${encodeURIComponent(st.activeName + "." + ext)}`; };
    if (byId("cad-dl-stl")) byId("cad-dl-stl").onclick = () => dl("stl");
    if (byId("cad-dl-step")) byId("cad-dl-step").onclick = () => dl("step");
    if (byId("cad-dl-3mf")) byId("cad-dl-3mf").onclick = () => dl("3mf");
    if (byId("cad-dl-obj")) byId("cad-dl-obj").onclick = () => dl("obj");
    if (byId("cad-dl-py")) byId("cad-dl-py").onclick = () => dl("py");

    // AI 3D Design Prompt Bar (routes to Helix with build123d + DFM + Blender tools)
    const aiForm = byId("cad-ai-form");
    if (aiForm) {
      aiForm.addEventListener("submit", (e) => {
        e.preventDefault();
        const promptTxt = byId("cad-ai-input").value.trim();
        if (!promptTxt) return;
        byId("cad-ai-input").value = "";
        const ctx = `Use your 3D CAD skills (build123d via cad_run_script, DFM checks via cad_dfm_check, and optional Blender render via cad_render) for model "${st.activeName}". Request: ${promptTxt}`;
        if (window.HelixSendFromCad) window.HelixSendFromCad(ctx);
      });
    }
  }

  async function saveScene() {
    if (!st.scene) return;
    setStatus("Building primitive assembly...");
    const res = await fetch("/api/cad/scene", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(st.scene),
    }).then((r) => r.json());
    if (res.ok) {
      st.activeName = res.name;
      await openModel(res.name);
    } else {
      setStatus(res.error || "Build failed", true);
    }
  }

  async function uploadFile(file) {
    setStatus(`Uploading ${file.name}...`);
    const buf = await file.arrayBuffer();
    const res = await fetch(`/api/cad/upload/${encodeURIComponent(file.name)}`, {
      method: "POST",
      headers: { "Content-Type": "application/octet-stream" },
      body: buf,
    }).then((r) => r.json());
    if (res.ok) {
      st.activeName = res.name;
      await loadModelList(true);
    } else {
      setStatus(res.error || "Upload failed", true);
    }
  }

  window.HelixCadStudio = {
    async open() {
      if (!st.mounted) {
        st.mounted = true;
        initWebGL();
        wireControls();
        switchPanelTab("code");
      }
      await loadModelList(true);
    },
    renderFrame,
  };
})();
