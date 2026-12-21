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
  pname = "chobitsctl";
  version = "0.1.0";
  pyproject = true;
  strictDeps = true;

  src = lib.fileset.toSource {
    root = ../..;
    fileset = lib.fileset.unions [
      ../../chobitsctl
      ../../schema/stack.schema.json
    ];
  };

  postUnpack = ''
    cp "$sourceRoot/schema/stack.schema.json" "$sourceRoot/chobitsctl/chobitsctl/stack.schema.json"
    sourceRoot="$sourceRoot/chobitsctl"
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

  pythonImportsCheck = [ "chobitsctl" ];

  meta = {
    description = "Unified stack configuration and service control CLI for Chobits";
    license = lib.licenses.agpl3Plus;
    mainProgram = "chobitsctl";
    platforms = lib.platforms.linux;
  };
}
