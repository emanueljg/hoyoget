{ rustPlatform
, lib
, openssl
, pkg-config
}:
rustPlatform.buildRustPackage (self: {
  pname = "hoyoget";
  version = "0.1.0";
  src =
    let
      fs = lib.fileset;
    in
    fs.toSource {
      root = ../.;
      fileset = fs.unions [
        ../src
        ../Cargo.lock
        ../Cargo.toml
      ];
    };

  buildInputs = [
    openssl.dev
  ];

  nativeBuildInputs = [
    pkg-config
  ];

  cargoLock.lockFile = ../Cargo.lock;
})
