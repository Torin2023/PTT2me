use base64::{engine::general_purpose::STANDARD, Engine};
use ptt2me::model_store::{embedded_model_manifest, model_directory, verify_model_directory};
use ptt2me::update_manifest::{
    select_artifact, verify_artifact, verify_envelope, ModelAvailability,
};
use std::{env, fs, io::BufReader, path::Path};

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    let key: [u8; 32] = STANDARD
        .decode(include_str!("../updates/public-key.txt").trim())
        .unwrap()
        .try_into()
        .unwrap();
    let model = embedded_model_manifest().unwrap();
    match args.as_slice() {
        [kind, file, manifest] if kind == "published-full" => {
            let release =
                verify_envelope(&fs::read(manifest).unwrap(), &key).expect("signed baseline");
            assert_eq!(release.version.to_string(), "3.0.1");
            assert_eq!(release.minimum_macos.to_string(), "15.0");
            assert_eq!(
                release.source_commit,
                "13aeb2ee5dcaa19fd58854b6946d248fbc3f51fa"
            );
            verify_artifact(
                BufReader::new(fs::File::open(file).unwrap()),
                &release.fresh_install,
            )
            .expect("baseline image signature binding");
        }
        [kind, release_path, support_path, variant, dmg, source, build] if kind == "target" => {
            let signed =
                verify_envelope(&fs::read(release_path).unwrap(), &key).expect("signed target");
            assert_eq!(signed.version.to_string(), "3.1.0");
            assert_eq!(signed.minimum_macos.to_string(), "15.0");
            assert_eq!(&signed.source_commit, source);
            assert_eq!(signed.build, build.parse::<u64>().unwrap());
            let verified =
                verify_model_directory(&model_directory(Path::new(support_path)), &model)
                    .expect("baseline contains the exact v4 model");
            assert!(std::ptr::eq(
                select_artifact(&signed, &verified.availability()),
                &signed.application_update
            ));
            assert!(std::ptr::eq(
                select_artifact(&signed, &ModelAvailability::Missing),
                &signed.fresh_install
            ));
            let artifact = match variant.as_str() {
                "update" => &signed.application_update,
                "full" => &signed.fresh_install,
                _ => panic!("unknown installation variant"),
            };
            verify_artifact(BufReader::new(fs::File::open(dmg).unwrap()), artifact)
                .expect("the exact candidate DMG matches the signed record");
            println!("PASS: signed {variant} image; healthy v4 selects Update, absent model selects Full");
        }
        [kind, support_path] if kind == "model" => {
            let path = model_directory(Path::new(support_path));
            verify_model_directory(&path, &model).expect("exact model failed verification");
            println!("{}", path.display());
        }
        _ => panic!("unknown installation QA command"),
    }
}
