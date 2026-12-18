{
  lib,
  buildPythonApplication,
  setuptools,
  click,
  jsonschema,
  tomli-w,
  unittestCheckHook,
  openssl,
}:

buildPythonApplication {
  pname = "misakactl";
  version = "0.1.0";
  pyproject = true;
  strictDeps = true;

  src = lib.fileset.toSource {
    root = ../..;
    fileset = lib.fileset.unions [
      ../../misakactl
      ../../schema/stack.schema.json
    ];
  };

  postUnpack = ''
    cp "$sourceRoot/schema/stack.schema.json" "$sourceRoot/misakactl/misakactl/stack.schema.json"
    sourceRoot="$sourceRoot/misakactl"
  '';

  build-system = [ setuptools ];

  dependencies = [
    click
    jsonschema
    tomli-w
  ];

  nativeCheckInputs = [
    unittestCheckHook
    openssl
  ];
  unittestFlags = [
    "-s"
    "tests"
  ];

  pythonImportsCheck = [ "misakactl" ];

  meta = {
    description = "Unified stack configuration and service control CLI for Misakas";
    license = lib.licenses.agpl3Plus;
    mainProgram = "misakactl";
    platforms = lib.platforms.linux;
  };
}
