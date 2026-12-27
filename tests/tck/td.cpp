// Use TDLib's native MTProto transport as an independent wire oracle.
// The harness supplies a fresh disposable account key on stdin, never argv.
#include "td/mtproto/Transport.h"
#include "td/mtproto/AuthKey.h"
#include <cstring>
#include <iostream>
#include <iterator>

struct Body : td::Storer {
  std::string bytes;
  size_t size() const override { return bytes.size(); }
  size_t store(td::uint8 *dst) const override {
    std::memcpy(dst, bytes.data(), size());
    return size();
  }
};
int main(int argc, char **argv) {
  if (argc != 2) return 1;
  td::mtproto::PacketInfo info;
  info.version = 2;
  td::uint64 id;
  std::string key(256, 0);
  std::cin.read(key.data(), 256);
  for (auto p : {&id, &info.salt, &info.session_id})
    std::cin.read(reinterpret_cast<char *>(p), 8);
  if (!std::cin) return 2;
  td::mtproto::AuthKey auth(id, std::move(key));
  Body body;
  body.bytes.assign(std::istreambuf_iterator<char>(std::cin), {});
  if (std::string(argv[1]) == "seal") {
    auto packet = td::mtproto::Transport::write(body, auth, &info);
    auto slice = packet.as_slice();
    std::cout.write(slice.data(), slice.size());
  } else {
    auto session = info.session_id, salt = info.salt;
    auto result = td::mtproto::Transport::read(td::MutableSlice(body.bytes), auth, &info);
    if (result.is_error() || session != info.session_id || salt != info.salt) return 3;
    auto bytes = result.ok().packet();
    std::cout.write(bytes.data(), bytes.size());
  }
}
