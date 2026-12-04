cask "moeka" do
  arch arm: "arm64", intel: "x86_64"

  # Bootstrap from the last published release; CI replaces this with the first
  # verified release in this repository, without inventing unpublished hashes.
  version "0.1.41"
  sha256 arm:   "54eb89c246972eb210bddcb5cbab6837d3220923afd01e9fe36d34e50489c734",
         intel: "7a7939dc072a5749e70a64af2b317c898fbbf8fec026aff072cf3d5f8e2f6a29"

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
