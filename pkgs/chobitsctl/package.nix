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

  src = ../../chobitsctl;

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
