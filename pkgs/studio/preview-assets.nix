{
  inputs,
  runCommand,
  stdenv,
  gzip,
}:
let
  system = stdenv.hostPlatform.system;
  offshape = inputs.offshape.packages.${system}.web;
  lefdef = inputs.lefdef.packages.${system}.static;
  sample = ../../examples/preview;
  manifests = map (id: builtins.fromJSON (builtins.readFile (../../preview-plugins + "/${id}/plugin.json"))) [
    "web"
    "lefdef"
    "offshape"
  ];
in
runCommand "chobits-studio-demo-assets" { } ''
  mkdir -p "$out/previews/web"
  cd "$out/previews"
  cat > catalog.json <<'JSON'
  ${builtins.toJSON manifests}
  JSON
  cp ${sample}/index.html web/
  cp -r ${lefdef} lefdef
  cp -r ${offshape} offshape
  chmod -R u+w lefdef offshape
  cp ${sample}/layout/* lefdef/
  cp ${sample}/load-layout.js lefdef/
  substituteInPlace lefdef/index.html \
    --replace-fail '</body>' '<script src="./load-layout.js"></script></body>'
  {
    printf 'window.__OFFSHAPE_OFFLINE_DATA__ = '
    ${gzip}/bin/gzip -dc ${sample}/models/plate.json.gz
    echo ';'
  } > offshape/plate.js
  substituteInPlace offshape/index.html \
    --replace-fail '</head>' '<script src="./plate.js"></script></head>'
''
