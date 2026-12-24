{
  config,
  lib,
  pkgs,
  ...
}:

let
  jsonFormat = pkgs.formats.json { };
  cfg = config.services.chobits;
in
{
  options.services.chobits.settings = lib.mkOption {
    type = jsonFormat.type;
    default = { };
    description = ''
      Declarative Chobits configuration materialized to `/etc/chobits/config.json`.
      Typed `services.chobits` and `services.chobits.worker` options populate defaults here,
      and explicit `services.chobits.settings` attributes override them.
    '';
  };

  config = lib.mkIf (cfg.settings != { }) {
    environment.etc."chobits/config.json".text = lib.mkDefault (
      builtins.toJSON cfg.settings + "\n"
    );
  };
}
