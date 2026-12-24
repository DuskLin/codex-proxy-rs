require_relative 'package-release'
require_relative 'toolchains'

# 自有标签和镜像与上游通道表分开，不写入跟随上游的 main
class DuskRelease
  REPOSITORY = 'DuskLin/codex-proxy-rs'
  IMAGE = "ghcr.io/#{REPOSITORY.downcase}"
  TAG = /\Adusk-v(\d+\.\d+\.\d+)\.([1-9]\d*)\z/
  attr_reader :tag, :version, :docker_version, :base, :revision

  def initialize(tag)
    match = TAG.match(tag)
    raise "Invalid personal release tag: #{tag}" unless match
    @tag = tag
    @base = ReleaseMetadata.release_version(match[1])
    @revision = Integer(match[2])
    raise 'Personal revision exceeds u64' if @revision >= 2**64
    @version = "#{base}+dusk.#{revision}"
    @docker_version = "#{base}-dusk.#{revision}"
  end

  def sort_key
    [ReleaseMetadata.sort_key(base), revision]
  end

  def platforms
    docker = ReleaseMetadata.platforms.select { |platform| platform['docker'] }
    raise 'Expected Linux amd64 and arm64' unless docker.map { |p| p['dockerPlatform'] }.sort == %w[linux/amd64 linux/arm64]
    docker
  end

  def check_base
    expected = ReleaseMetadata.release_version(YAML.load_file('release/version.yaml').fetch('version'))
    raise "Expected stable base #{expected}, got #{base}" unless expected == base
  end

  def verify_ref
    check_base
    raise 'Unexpected repository or ref' unless ENV.fetch('GITHUB_REPOSITORY') == REPOSITORY &&
      ENV.fetch('GITHUB_REF') == "refs/tags/#{tag}"
    sha = ReleaseMetadata.git('rev-parse', 'HEAD')
    raise 'Tag no longer points to this commit' unless ReleaseMetadata.git('rev-parse', "refs/tags/#{tag}^{commit}") == sha
    raise 'Tag must be on custom' unless ReleaseMetadata.git('merge-base', sha, 'origin/custom') == sha
    sha
  end

  def outputs
    sha = verify_ref
    BuildToolchains.read.merge(
      'git_sha' => sha, 'version' => version, 'docker_version' => docker_version,
      'image' => IMAGE, 'build_time' => Time.now.utc.iso8601,
      'matrix' => JSON.generate('include' => platforms)
    )
  end

  def stage(arch)
    check_base
    platform = platforms.find { |p| p['arch'] == arch } or raise 'Unknown Docker architecture'
    sha = ReleaseMetadata.git('rev-parse', 'HEAD')
    ReleaseMetadata.seal_manifest('version' => version, 'git_sha' => sha)
    raise 'Missing management UI' unless File.file?('dist/frontend/index.html')
    root = ReleasePackage.archive(platform, docker_version, "dist/binaries/linux-#{arch}")
    # 从刚归档的目录准备 runtime-prebuilt，两个产物无需二次编译或重新生成清单
    target = "dist/docker/linux-#{arch}"
    FileUtils.mkdir_p(target)
    FileUtils.cp("#{root}/#{ReleaseMetadata::APP_NAME}", target)
    FileUtils.cp_r("#{root}/plugins", target)
    FileUtils.cp_r("#{root}/web", 'dist/docker')
  end

  def assets
    check_base
    dir = 'dist/release'
    expected = platforms.map { |p| ReleaseMetadata.archive_name(docker_version, p) }
    raise 'Unexpected archive set' unless Dir.children(dir).sort == expected.sort
    expected.each do |name|
      raise "Invalid size: #{name}" unless File.size("#{dir}/#{name}").between?(1, 500 * 1024 * 1024)
    end
    overlay = File.read('deploy/compose.custom.yaml')
    raise 'Invalid image override' unless overlay.sub!(/\$\{CPR_DUSK_VERSION:\?[^}]+\}/, docker_version)
    image = "#{IMAGE}:#{docker_version}"
    raise 'Invalid personal Compose override' unless overlay.include?("image: #{image}\n") &&
      overlay.include?("CPR_UPDATE_REPOSITORY: #{REPOSITORY}\n")
    File.write("#{dir}/compose.custom.yaml", overlay)
    compose = File.read('deploy/compose.yaml')
    raise 'Missing upstream image' unless compose.sub!('ghcr.io/zyycn/codex-proxy-rs:latest', image)
    raise 'Missing upstream repository' unless compose.sub!('CPR_UPDATE_REPOSITORY: zyycn/codex-proxy-rs',
                                                           "CPR_UPDATE_REPOSITORY: #{REPOSITORY}")
    File.write("#{dir}/compose.yaml", compose)
    FileUtils.cp('deploy/config.example.yaml', dir)
    ReleasePackage.checksums(dir)
  end
end

if $PROGRAM_NAME == __FILE__
  command, tag, arch = ARGV
  release = DuskRelease.new(tag.to_s)
  case command
  when 'check'
    release.check_base
    puts "#{release.tag} -> #{DuskRelease::IMAGE}:#{release.docker_version} (#{release.version})"
  when 'outputs'
    release.outputs.each { |key, value| puts "#{key}=#{value}" }
  when 'stage' then release.stage(arch)
  when 'assets' then release.assets
  else abort 'usage: dusk-release.rb check|outputs|stage|assets TAG [ARCH]'
  end
end
