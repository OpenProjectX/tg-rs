use grammers_crypto::{AuthKey, decrypt_data_v2, encrypt_data_v2, get_padding_data_v2};
use grammers_tl_types::{Deserializable, Serializable, enums, functions};
use std::io::{self, Read, Write};
fn main() {
    let mut data = vec![];
    io::stdin().read_to_end(&mut data).unwrap();
    let auth = AuthKey::from_bytes(data[..256].try_into().unwrap());
    let mut out = io::stdout();
    match std::env::args().nth(1).unwrap().as_str() {
        "seal" => {
            let mut body = data[264..].to_vec();
            let (pad, n) = get_padding_data_v2(body.len());
            body.extend(&pad[..n]);
            let msg = encrypt_data_v2(&mut body, &auth);
            out.write_all(&auth.key_id()).unwrap();
            out.write_all(&msg).unwrap();
            out.write_all(&body).unwrap();
        }
        "state" => out
            .write_all(&functions::updates::GetState {}.to_bytes())
            .unwrap(),
        "open" => {
            let (header, frame) = data.split_at_mut(280);
            let body = decrypt_data_v2(frame, &auth).unwrap();
            assert_eq!(&body[..16], &header[264..]);
            let n = i32::from_le_bytes(body[28..32].try_into().unwrap()) as usize;
            if body[44..48] == 0xa56c2a3eu32.to_le_bytes() {
                let s = enums::updates::State::from_bytes(&body[44..]).unwrap();
                assert_eq!(s.to_bytes(), body[44..32 + n]);
            }
            out.write_all(&body[16..32 + n]).unwrap();
        }
        _ => panic!("unknown mode"),
    }
}
