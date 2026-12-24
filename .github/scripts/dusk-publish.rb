require_relative 'dusk-release'
require_relative 'publish-release'

# 在仓库发布锁内合并已验证平台，校验草稿后开放两个更新入口
module DuskPublication
  IMAGE = DuskRelease::IMAGE
  REPOSITORY = DuskRelease::REPOSITORY

  def self.check_order(release, github_tag, docker_version)
    if github_tag && (release.sort_key <=> DuskRelease.new(github_tag).sort_key) <= 0
      raise "GitHub already at #{github_tag}, refusing to overwrite or downgrade"
    end
    return unless docker_version
    tag = docker_version.sub(/\A(\d+\.\d+\.\d+)-dusk\.(\d+)\z/, 'dusk-v\1.\2')
    # 上一次可能已提升镜像，却在公开草稿时中断，允许同一未公开版本重试
    if (release.sort_key <=> DuskRelease.new(tag).sort_key).negative?
      raise "Docker already at #{docker_version}, refusing to downgrade"
    end
  end

  def self.guard(release)
    sha = release.verify_ref
    api = PublishedChannels::Publisher.new(REPOSITORY)
    existing = api.api("repos/#{REPOSITORY}/releases/tags/#{release.tag}", optional: true)
    raise 'Release is already public' if existing && !existing.fetch('draft')
    check_order(release, ReleasePublication.latest_release(REPOSITORY), ReleasePublication.latest_image(IMAGE))
    sha
  end

  def self.assemble(release)
    sha = guard(release)
    sources = release.platforms.map do |platform|
      digest = File.read("dist/digests/linux-#{platform.fetch('arch')}.txt").strip
      raise 'Invalid platform digest' unless digest.match?(/\Asha256:[a-f0-9]{64}\z/)
      "#{IMAGE}@#{digest}"
    end
    candidate = "#{IMAGE}:candidate-#{ENV.fetch('GITHUB_RUN_ID')}-#{ENV.fetch('GITHUB_RUN_ATTEMPT')}"
    ReleasePublication.run('docker', 'buildx', 'imagetools', 'create', '-t', candidate, *sources)
    digest = ReleasePublication.image_digest(candidate)
    configs = JSON.parse(ReleasePublication.run('docker', 'buildx', 'imagetools', 'inspect',
                                               "#{IMAGE}@#{digest}", '--format', '{{json .Image}}'))
    validate_images(configs, release, sha)
    digest
  end

  def self.validate_images(configs, release, sha)
    platforms = configs.values.map do |config|
      labels = config.fetch('config').fetch('Labels')
      raise 'Image identity mismatch' unless labels['org.opencontainers.image.revision'] == sha &&
        labels['org.opencontainers.image.version'] == release.docker_version &&
        labels['org.opencontainers.image.source'] == "https://github.com/#{REPOSITORY}"
      "#{config.fetch('os')}/#{config.fetch('architecture')}"
    end
    raise 'Incomplete platform set' unless platforms.sort == release.platforms.map { |p| p.fetch('dockerPlatform') }.sort
  end

  def self.verify_draft(draft, release)
    raise 'Unexpected GitHub release' unless draft.fetch('draft') && !draft.fetch('prerelease') &&
      draft.fetch('tag_name') == release.tag
    files = Dir.children('dist/release').sort
    assets = draft.fetch('assets')
    raise 'Unexpected release assets' unless assets.map { |a| a.fetch('name') }.sort == files
    assets.each do |asset|
      path = File.join('dist/release', asset.fetch('name'))
      raise "Unverified release asset: #{path}" unless asset.fetch('state') == 'uploaded' &&
        asset.fetch('size') == File.size(path) && asset.fetch('digest') == "sha256:#{Digest::SHA256.file(path).hexdigest}"
    end
  end

  def self.publish(release, digest, id)
    raise 'Invalid digest or release ID' unless digest.match?(/\Asha256:[a-f0-9]{64}\z/) && id.match?(/\A\d+\z/)
    api = PublishedChannels::Publisher.new(REPOSITORY)
    endpoint = "repos/#{REPOSITORY}/releases/#{id}"
    verify_draft(api.api(endpoint), release)
    guard(release)
    ReleasePublication.tag(IMAGE, digest, release.docker_version)
    ReleasePublication.tag(IMAGE, digest, 'latest')
    api.api(endpoint, method: 'PATCH', data: { draft: false, make_latest: 'true' })
    raise 'Latest release does not match' unless ReleasePublication.latest_release(REPOSITORY) == release.tag
    puts "Published #{release.tag} and #{IMAGE}:#{release.docker_version} (#{digest})"
  end
end

if $PROGRAM_NAME == __FILE__
  release = DuskRelease.new(ENV.fetch('GITHUB_REF_NAME'))
  case ARGV
  when ['assemble'] then puts "digest=#{DuskPublication.assemble(release)}"
  when ['publish'] then DuskPublication.publish(release, ENV.fetch('DIGEST'), ENV.fetch('RELEASE_ID'))
  else abort 'usage: dusk-publish.rb assemble|publish'
  end
end
