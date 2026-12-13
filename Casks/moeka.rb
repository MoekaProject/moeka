cask "moeka" do
  arch arm: "arm64", intel: "x86_64"

  # Bootstrap from the last published release; CI replaces this with the first
  # verified release in this repository, without inventing unpublished hashes.
  version "0.1.42"
  sha256 arm:   "82022173688535644dcae160c3e227bb4250e644abaeebe011432722208c5baa",
         intel: "4d7d3f96f78635a2f0bf7a5771869d5c9de68f0569fcb9deb62fb8fd924cf603"

  release_repository = version.to_s == "0.1.37" ? "community" : "moeka"
  url "https://github.com/MoekaProject/#{release_repository}/releases/download/v#{version}/Moeka-macos-#{arch}.dmg"
  name "Moeka"
  desc "Markdown editor"
  homepage "https://moeka.app/"

  livecheck do
    url "https://github.com/MoekaProject/moeka"
    strategy :github_releases
  end

  auto_updates true
  depends_on macos: :monterey

  app "Moeka.app"
end
