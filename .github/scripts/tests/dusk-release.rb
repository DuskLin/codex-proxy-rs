require 'tmpdir'
require_relative '../dusk-publish'

# 使用临时打包目录，不访问 GitHub、GHCR 或现有 dist
def must_reject
  yield
rescue RuntimeError
  return
else
  raise 'Expected release check to fail'
end

candidate = DuskRelease.new('dusk-v3.68.1.10')
raise unless candidate.version == '3.68.1+dusk.10' && candidate.docker_version == '3.68.1-dusk.10'
%w[v3.68.1 dusk-v3.68.1.0 dusk-v3.68.1.01 dusk-v3.68.1.1.2 dusk-v3.68.1-rc.1.1 dusk-v3.68.1.18446744073709551616].each do |tag|
  must_reject { DuskRelease.new(tag) }
end
DuskPublication.check_order(candidate, nil, nil)
DuskPublication.check_order(candidate, 'dusk-v3.68.1.9', '3.68.1-dusk.9')
DuskPublication.check_order(candidate, nil, candidate.docker_version)
DuskPublication.check_order(DuskRelease.new('dusk-v3.68.2.1'), candidate.tag, candidate.docker_version)
must_reject { DuskPublication.check_order(candidate, candidate.tag, nil) }
must_reject { DuskPublication.check_order(candidate, 'dusk-v3.68.1.11', nil) }
must_reject { DuskPublication.check_order(candidate, nil, '3.68.2-dusk.1') }
must_reject { DuskPublication.check_order(candidate, 'v3.68.1', nil) }

sha = ReleaseMetadata.git('rev-parse', 'HEAD')
labels = { 'org.opencontainers.image.version' => candidate.docker_version,
           'org.opencontainers.image.revision' => sha,
           'org.opencontainers.image.source' => "https://github.com/#{DuskRelease::REPOSITORY}" }
images = %w[amd64 arm64].to_h do |arch|
  ["linux/#{arch}", { 'os' => 'linux', 'architecture' => arch, 'config' => { 'Labels' => labels } }]
end
DuskPublication.validate_images(images, candidate, sha)
must_reject { DuskPublication.validate_images(images, candidate, 'different-sha') }
must_reject { DuskPublication.validate_images(images.reject { |k, _| k == 'linux/arm64' }, candidate, sha) }

root = Dir.pwd
Dir.mktmpdir('test-release-', root) do |tmp|
  Dir.chdir(tmp) do
    FileUtils.mkdir_p(%w[release deploy dist/frontend])
    File.symlink("#{root}/backend", 'backend')
    FileUtils.cp("#{root}/release/platforms.yaml", 'release')
    File.write('release/version.yaml', "version: 3.68.1\n")
    %w[compose.yaml compose.custom.yaml config.example.yaml].each { |f| FileUtils.cp("#{root}/deploy/#{f}", 'deploy') }
    File.write('dist/frontend/index.html', 'test web')
    must_reject { DuskRelease.new('dusk-v3.68.2.1').check_base }
    candidate.platforms.each do |platform|
      arch = platform.fetch('arch')
      bin = "dist/binaries/linux-#{arch}"
      FileUtils.mkdir_p(bin)
      File.write("#{bin}/codex-proxy-rs", "test binary #{arch}")
      candidate.stage(arch)
      archive = "dist/release/#{ReleaseMetadata.archive_name(candidate.docker_version, platform)}"
      extract = "extracted-#{arch}"
      FileUtils.mkdir_p(extract)
      raise unless system('tar', '-xzf', archive, '-C', extract)
      %w[codex-proxy-rs web/dist/index.html plugins/official/plugin-release-manifest.json].each do |file|
        source = file.start_with?('web/') ? 'dist/docker' : "dist/docker/linux-#{arch}"
        raise "Image/archive mismatch for #{file}" unless FileUtils.compare_file("#{source}/#{file}", "#{extract}/codex-proxy-rs/#{file}")
      end
      manifest = JSON.parse(File.read("dist/docker/linux-#{arch}/plugins/official/plugin-release-manifest.json"))
      raise unless manifest['gateway_version'] == candidate.version && manifest['gateway_git_sha'] == sha
      FileUtils.chmod_R('u+w', 'dist/docker')
      FileUtils.rm_rf('dist/docker')
    end
    candidate.assets
    dir = 'dist/release'
    %w[compose.yaml compose.custom.yaml].each do |file|
      content = File.read("#{dir}/#{file}")
      raise unless content.include?("#{DuskRelease::IMAGE}:#{candidate.docker_version}") &&
        content.include?("CPR_UPDATE_REPOSITORY: #{DuskRelease::REPOSITORY}") && !content.include?('zyycn/')
    end
    checksums = File.readlines("#{dir}/checksums.txt")
    raise unless checksums.length == 5
    checksums.each do |line|
      digest, name = line.split
      raise unless Digest::SHA256.file("#{dir}/#{name}").hexdigest == digest
    end
    assets = Dir.children(dir).map do |name|
      { 'name' => name, 'state' => 'uploaded', 'size' => File.size("#{dir}/#{name}"),
        'digest' => "sha256:#{Digest::SHA256.file("#{dir}/#{name}").hexdigest}" }
    end
    draft = { 'tag_name' => candidate.tag, 'draft' => true, 'prerelease' => false, 'assets' => assets }
    DuskPublication.verify_draft(draft, candidate)
    must_reject { DuskPublication.verify_draft(draft.merge('draft' => false), candidate) }
    must_reject { DuskPublication.verify_draft(draft.merge('assets' => assets.drop(1)), candidate) }
    assets.first['digest'] = 'sha256:invalid'
    must_reject { DuskPublication.verify_draft(draft, candidate) }
  ensure
    FileUtils.chmod_R('u+w', Dir.glob('{package,extracted-*,dist}'))
  end
end
puts 'Personal release checks passed'
